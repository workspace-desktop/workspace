// Adding parts to the bar in edit mode: the plus signs in the gaps, the tray of
// parts (tray.js), and the room a new part gets while its picture flies there.
//
// While the layout is edited, every slot has its spacing in the plus signs
// instead of in the box, so that a gap can open and close without a jump. A
// gap belongs to the part before it and moves along with it.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Graphene from 'gi://Graphene';
import Gtk from 'gi://Gtk?version=4.0';

import { CARRY_CSS, attachCarry, isHeld } from './carry.js';
import { inEditMode, endEditMode, onEditMode } from './edit-flag.js';
import { extHide, insertAt, removeSpacer, upsertExt } from './items.js';
import { SPACER, firstSettings, partList, partPicture } from './parts.js';
import { Gap, Motion, Room, Stage } from './stage.js';
import { grownFrom } from './surface.js';
import { Tray } from './tray.js';

const SLOTS = ['start', 'center', 'end'];
const SPACING = 8; // of a slot outside edit mode
const IDLE = 20;
const ACTIVE = 34;
const AIR = 10; // around a plus sign, along the bar
const ROOM_WAIT = 0.02;

export const INSERT_CSS =
    '.bar-surface button.bar-insert-point { padding: 0; margin: 0; min-width: 0; min-height: 0; border-radius: 99px; color: @workspace_accent; background: alpha(@workspace_accent, 0.17); transition: background-color 100ms, color 100ms; }'
    + '.bar-surface button.bar-insert-point:hover { color: @workspace_accent; background: alpha(@workspace_accent, 0.34); }'
    + '.bar-surface button.bar-insert-point.active { color: @workspace_accent_fg; background: @workspace_accent; }'
    + '.bar-ring { border: 2px solid @workspace_accent; border-radius: 99px; }'
    + '.bar-light { background: linear-gradient(to right, alpha(#ffffff, 0), alpha(#ffffff, 0.55), alpha(#ffffff, 0)); }'
    + '.bar-light.vertical { background: linear-gradient(to bottom, alpha(#ffffff, 0), alpha(#ffffff, 0.55), alpha(#ffffff, 0)); }'
    + CARRY_CSS;

let openTray = null; // one tray for all bars of this process

// When the part before the selected gap disappears, its two gaps become one.
// On a packed bar the surviving gap can belong to the previous slot.
export function gapAfterEdit(active, previous, next, packed, removedSpacer = null) {
    if (!active) return null;
    // Removing a spacer renumbers later spacers. Follow the visual position
    // instead of a key that may now belong to a different spacer.
    if (removedSpacer !== null && previous.length === next.length + 1) {
        const removed = previous.findIndex(g => g._at === `${g._slot}/spacer:${removedSpacer}`);
        const selected = previous.indexOf(active);
        if (removed > 0 && selected >= 0) return next[selected < removed ? selected : selected - 1];
    }
    if (next.includes(active)) return active;
    const before = previous[previous.indexOf(active) - 1];
    return before && (packed || before._slot === active._slot) && next.includes(before) ? before : null;
}

/**
 * `window` and `overlay`: the bar's; `slots`: { start, center, end }; `packed`:
 * the slots follow each other instead of sitting at both ends and in the
 * middle; `getItems()` and `apply(items)`: the bar's items (inbar.js);
 * `busy()`: the popup editor is open on this bar and previews its own changes,
 * so the bar shows no plus signs and gives and takes no parts; `left()`: the
 * plus signs are gone.
 */
export function attachInsert({ app, LayerShell, window, overlay, slots, packed, host, getBarCfg, still, getItems, apply, busy, left }) {
    const motion = new Motion(overlay, still);
    const fx = new Stage();
    fx.set_can_target(false);
    overlay.add_overlay(fx);

    const horizontal = () => ['top', 'bottom'].includes(getBarCfg().edge || 'top');
    const thickness = () => (horizontal() ? overlay.get_height() : overlay.get_width()) || getBarCfg().size || 32;
    const showing = () => inEditMode() && !busy();

    let gone = false; // the bar is being taken down
    let seated = false; // the plus signs are in the slots
    let seatedAcross = null; // and for which direction of the bar
    let leaving = false;
    let limit = 0; // ends leave() on a bar that is not drawn
    let gaps = []; // in the order of the bar
    let active = null; // the gap in use
    let removingSpacer = null; // its old index during the synchronous placement change
    let clicks = 0; // on plus signs: the answer to an old one opens nothing
    let tray = null;
    let place = null; // where the bar was on its screen when the tray opened
    const rooms = new Map(); // uuid -> { room, slot, landed, shown }
    const ghosts = new Map(); // uuid -> Room, for parts that hide themselves
    const watched = new WeakSet();

    // --- the plus signs -------------------------------------------------------

    const kidsOf = (box) => {
        const kids = [];
        for (let c = box.get_first_child(); c; c = c.get_next_sibling()) kids.push(c);
        return kids;
    };

    // The part that `room` waits for, while that has not loaded yet.
    const waiting = (room) => [...rooms].find(([uuid, r]) => r.room === room && !host.extensionWidget(uuid))?.[0];

    const orderOf = (uuid) => getItems().find((it) => it?.uuid === uuid)?.order;

    function seatRoom(uuid, r) {
        const order = orderOf(uuid);
        if (!Number.isInteger(order)) return;
        const box = slots[r.slot];
        const widget = host.extensionWidget(uuid);
        let after = null;
        for (const kid of kidsOf(box)) {
            if (kid instanceof Gap || kid === r.room || kid === widget) continue;
            const other = kid instanceof Room ? waiting(kid) : null;
            if (kid instanceof Room && !other) continue;
            if (((other ? orderOf(other) : kid._barOrder) ?? 0) < order) after = kid;
        }
        if (r.room.get_parent() !== box) return;
        // Behind the gap that belongs to the part before it.
        const next = after ? after.get_next_sibling() : box.get_first_child();
        if (next instanceof Gap && next !== r.room) after = next;
        if (r.room.get_prev_sibling() !== after) box.reorder_child_after(r.room, after);
    }

    // The parts of a slot: a room and the part that it is for count as one.
    function unitsOf(slot) {
        const units = [];
        for (const kid of kidsOf(slots[slot])) {
            if (kid instanceof Gap || kid._carry) continue;
            const hit = kid instanceof Room ? null : host.identify(kid);
            const key = kid._key ?? (hit?.kind === 'extension' ? `ext:${hit.uuid}` : hit ? `spacer:${hit.spacerIndex}` : 'other');
            const known = units.find((u) => u.key === key);
            if (known) known.kids.push(kid);
            else units.push({ key, kids: [kid], uuid: hit?.uuid });
        }
        return units;
    }

    // A part that shows nothing right now (media without a player) would leave
    // two plus signs next to each other and no way to find it.
    function ghostsFor(slot) {
        for (const kid of kidsOf(slots[slot])) {
            const hit = kid instanceof Gap || kid instanceof Room ? null : host.identify(kid);
            if (hit?.kind !== 'extension') continue;
            const { uuid } = hit;
            if (isHeld(carry, uuid)) continue;
            if (!watched.has(kid)) {
                watched.add(kid);
                kid.connect('notify::visible', () => {
                    if (seated && !leaving && !rooms.has(uuid) && !isHeld(carry, uuid)) GLib.idle_add(GLib.PRIORITY_DEFAULT, () => (sync(), GLib.SOURCE_REMOVE));
                });
            }
            const ghost = ghosts.get(uuid);
            const along = horizontal() ? Gtk.Orientation.HORIZONTAL : Gtk.Orientation.VERTICAL;
            if (rooms.has(uuid) || (kid.get_visible() && kid.measure(along, -1)[1] > 4)) {
                if (ghost) dropRoom(ghost);
                ghosts.delete(uuid);
            } else if (!ghost) {
                const { widget } = partPicture(uuid);
                const [w, h] = [Gtk.Orientation.HORIZONTAL, Gtk.Orientation.VERTICAL].map((o) => widget.measure(o, -1)[1]);
                const scale = Math.min(1, (thickness() - 16) / (horizontal() ? h : w));
                const holder = new Stage(Math.round(w * scale), Math.round(h * scale));
                holder.put(widget, { x: w * scale / 2, y: h * scale / 2, scale });
                holder.set_opacity(0.4);
                const room = new Room(horizontal(), holder);
                room._key = `ext:${uuid}`;
                room._uuid = uuid;
                room.set_tooltip_text(`${partList(host.listExtensions()).find((p) => p.id === uuid)?.label ?? 'This part'} shows up here when it has something to show`);
                room.length = (horizontal() ? w : h) * scale + 8;
                slots[slot].insert_child_after(room, kid);
                ghosts.set(uuid, room);
            } else if (ghost.get_prev_sibling() !== kid) {
                slots[slot].reorder_child_after(ghost, kid); // the part has moved
            }
        }
    }

    function dropRoom(room) {
        room.get_parent()?.remove(room);
        if (room.child instanceof Stage) room.child.clear();
        room.clear();
    }

    // While the layout is edited, parts are things to drag and take no clicks of
    // their own. After Done they do at once, before the plus signs are gone.
    function holdStill(on) {
        for (const slot of SLOTS) {
            slots[slot].set_cursor_from_name(on ? 'grab' : null);
            for (const kid of kidsOf(slots[slot])) {
                if (!(kid instanceof Gap || kid instanceof Room)) kid.set_can_target(!on);
            }
        }
    }

    /** Puts a plus sign in every gap of what the slots hold now. */
    function sync() {
        if (gone) return; // its parts still unload, and each of them calls this
        if (!showing() && !rooms.size) {
            if (seated && !leaving) leave();
            return;
        }
        const across = horizontal();
        if (seated && seatedAcross !== across) unseat();
        const first = !seated;
        if (first) {
            seated = true;
            seatedAcross = across;
            for (const slot of SLOTS) slots[slot].set_spacing(0);
        }
        const back = leaving;
        leaving = false;
        if (back) {
            if (limit) GLib.source_remove(limit);
            limit = 0;
            for (const room of ghosts.values()) dropRoom(room);
            ghosts.clear();
        }
        for (const [uuid, r] of rooms) {
            arrive(uuid, r);
            seatRoom(uuid, r);
        }
        // A removed part is no longer in the slot that ghostsFor walks.
        // Drop its stand-in before counting gaps, also when it changed slots.
        for (const [uuid, ghost] of ghosts) {
            if (host.extensionWidget(uuid)?.get_parent() !== ghost.get_parent()) {
                dropRoom(ghost);
                ghosts.delete(uuid);
            }
        }
        holdStill(showing());
        const old = new Map(gaps.map((g) => [g._at, g]));
        const next = [];
        for (const slot of SLOTS) {
            const box = slots[slot];
            ghostsFor(slot);
            const units = unitsOf(slot);
            const wanted = units.map((u) => ({ at: `${slot}/${u.key}`, after: u.kids[u.kids.length - 1] }));
            // In a packed bar the gap behind one slot is the one before the next.
            if (!packed || !next.length) wanted.unshift({ at: `${slot}/^`, after: null });
            wanted.forEach(({ at, after }, i) => {
                let gap = old.get(at);
                old.delete(at);
                if (!gap) {
                    gap = new Gap(across, use);
                    gap._at = at;
                    gap._slot = slot;
                    box.insert_child_after(gap, after);
                } else if (gap.get_prev_sibling() !== after) {
                    box.reorder_child_after(gap, after);
                }
                const edge = (i === 0 && !after) || i === wanted.length - 1;
                gap._rest = edge ? 0 : SPACING;
                if (first) gap.length = gap.spring.jump(gap._rest).value;
                next.push(gap);
            });
        }
        if (tray) active = gapAfterEdit(active, gaps, next, packed, removingSpacer);
        for (const gap of old.values()) dropGap(gap);
        gaps = next;
        if (active && !gaps.includes(active)) {
            active = null;
            if (!tray && openTray === closeTray) openTray = null;
        }
        measure(first || back ? 0 : ROOM_WAIT);
        tray?.refresh(parts());
    }

    // A part on its way counts as added once it has landed.
    const parts = () => partList(host.listExtensions())
        .map((p) => (rooms.get(p.id)?.landed === false ? { ...p, used: false } : p));

    function dropGap(gap) {
        gap.get_parent()?.remove(gap);
        gap.clear();
    }

    // How large every plus sign is, from what it is used for.
    function measure(wait = 0) {
        const most = thickness();
        const alone = gaps.length === 1;
        // Also while a part still loads: then sync() cannot take the gaps away yet.
        const hide = leaving || !showing();
        const covered = !!(active || tray); // the tray would lie over the tooltips
        for (const ghost of ghosts.values()) ghost.set_has_tooltip(!covered);
        for (const gap of gaps) {
            if (carry.holds(gap)) {
                gap.size = gap.disc.jump(0).value;
                gap.length = gap.spring.jump(0).value;
                continue;
            }
            const on = !hide && (gap === active || alone);
            const size = hide ? 0 : Math.min(on ? ACTIVE : IDLE, most - (on ? 4 : 8));
            const length = hide ? gap._rest : size + (gap._rest ? AIR : AIR / 2);
            if (on) gap.button.add_css_class('active');
            else gap.button.remove_css_class('active');
            gap.button.set_tooltip_text(hide || covered ? null : 'Add a part here');
            if (gap.disc.to !== size) motion.spring(gap.disc.go(size, wait), (v) => { gap.size = v; });
            if (gap.spring.to !== length) motion.spring(gap.spring.go(length, wait), (v) => { gap.length = v; });
        }
    }

    function leave() {
        leaving = true;
        active = null;
        holdStill(false);
        measure();
        for (const room of ghosts.values()) {
            room.child?.set_opacity(0);
            motion.spring(room.spring.jump(room.length).go(0), (v) => { room.length = v; });
        }
        const end = () => {
            unseat();
            left();
        };
        motion.run(() => {
            if (!leaving) return false;
            if ([...ghosts.values(), ...gaps].some((g) => !g.spring.resting || g.disc?.resting === false)) return true;
            end();
            return false;
        });
        limit ||= GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1500, () => {
            limit = 0;
            if (leaving) end();
            return GLib.SOURCE_REMOVE;
        });
    }

    // Back to an ordinary bar: the box's own spacing again.
    function unseat() {
        if (limit) GLib.source_remove(limit);
        limit = 0;
        for (const gap of gaps) dropGap(gap);
        for (const room of ghosts.values()) dropRoom(room);
        ghosts.clear();
        gaps = [];
        active = null;
        seated = leaving = false;
        for (const slot of SLOTS) slots[slot].set_spacing(SPACING);
        holdStill(false);
    }

    /**
     * The part of the bar at (x, y), also when it is only a stand-in:
     * `{ kind, uuid or spacerIndex, widget }`, or null.
     */
    function partAt(x, y) {
        const row = slots.start.get_parent();
        const [ok, p] = overlay.compute_point(row, new Graphene.Point({ x, y }));
        const picked = ok ? row.pick(p.x, p.y, Gtk.PickFlags.NON_TARGETABLE) : null;
        for (let c = picked; c && c !== row; c = c.get_parent()) {
            if (c instanceof Room) return c._uuid ? { kind: 'extension', uuid: c._uuid, widget: c } : null;
        }
        const hit = picked ? host.identify(picked) : null;
        return hit && { ...hit, widget: hit.kind === 'extension' ? host.extensionWidget(hit.uuid) : picked };
    }

    // The host's sequence of a slot, with the parts that still load.
    function sequence(slot) {
        const out = host.slotSequence(slot);
        let at = 0;
        for (const kid of kidsOf(slots[slot])) {
            const uuid = waiting(kid);
            if (uuid) out.splice(at, 0, { kind: 'extension', uuid });
            if (uuid || host.identify(kid)) at++;
        }
        return out;
    }

    /**
     * Where in its slot a gap is, counted in parts, but without the part
     * `except`. Read from the bar as it is now.
     */
    function positionOf(gap, except = null) {
        let at = 0;
        for (let c = gap.get_prev_sibling(); c; c = c.get_prev_sibling()) {
            const uuid = waiting(c);
            const hit = uuid ? { uuid } : host.identify(c);
            if (hit && !(except && hit.uuid === except)) at++;
        }
        return at;
    }

    // --- where the bar is -----------------------------------------------------

    function screen() {
        const surface = window.get_surface();
        const monitor = surface ? window.get_display().get_monitor_at_surface(surface) : null;
        const area = monitor?.get_geometry();
        return area ? { monitor, name: monitor.get_connector(), width: area.width, height: area.height } : null;
    }

    // Without an answer from the Core, a bar that fills its edge sits at its margins.
    function guess(on) {
        const cfg = getBarCfg();
        const [w, h] = [window.get_width(), window.get_height()];
        const m = cfg.margin ?? {};
        if (cfg.mode === 'free') return { x: cfg.x || 0, y: cfg.y || 0 };
        return {
            top: { x: (on.width - w) / 2, y: m.top || 0 },
            bottom: { x: (on.width - w) / 2, y: on.height - h - (m.bottom || 0) },
            left: { x: m.left || 0, y: (on.height - h) / 2 },
            right: { x: on.width - w - (m.right || 0), y: (on.height - h) / 2 },
        }[cfg.edge || 'top'];
    }

    function findPlace(on, done) {
        const answer = (p) => done({ width: window.get_width(), height: window.get_height(), ...p });
        Gio.DBus.session.call('org.workspacedesktop.Core', '/org/workspacedesktop/Outputs', 'org.workspacedesktop.Outputs1',
            'BarPlaces', new GLib.Variant('(s)', [getBarCfg().id]), new GLib.VariantType('(a(siiii))'),
            Gio.DBusCallFlags.NO_AUTO_START, 400, null, (bus, result) => {
                let mine = null;
                try {
                    const all = bus.call_finish(result).deepUnpack()[0];
                    // A screen without a name can only be told apart when it is the only one.
                    mine = all.find((p) => p[0] === on.name) ?? (!on.name && all.length === 1 ? all[0] : null);
                } catch (e) { /* the guess below */ }
                if (!mine) return answer({ ...guess(on), guessed: true });
                const [, x, y, width, height] = mine;
                answer({ x, y, width, height });
            });
    }

    // The bar's top left now. While the tray is open, a bar as long as its parts
    // grows from the side it is aligned to, and a thicker one grows from its edge.
    function origin() {
        return { ...place, ...grownFrom(place, [window.get_width(), window.get_height()], getBarCfg(), packed) };
    }

    // A side bar gets wider when a part does not fit into it.
    const depth = () => (horizontal() ? { height: window.get_height() } : { width: window.get_width() });

    function middleOf(widget) {
        const [ok, p] = widget.compute_point(overlay, new Graphene.Point({ x: widget.get_width() / 2, y: widget.get_height() / 2 }));
        return ok ? { x: p.x, y: p.y } : null;
    }

    function onScreen(widget) {
        const p = middleOf(widget);
        const o = origin();
        return p && { x: o.x + p.x, y: o.y + p.y };
    }

    // --- the tray -------------------------------------------------------------

    // The edge that the tray opens away from. A free bar can be anywhere, so
    // that is the nearer one.
    function trayEdge(on) {
        const { mode, edge } = getBarCfg();
        if (mode !== 'free') return edge || 'top';
        const { x, y, width, height } = { ...origin(), ...depth() };
        if (horizontal()) return y + height / 2 < on.height / 2 ? 'top' : 'bottom';
        return x + width / 2 < on.width / 2 ? 'left' : 'right';
    }

    // A click on a plus sign.
    function use(gap) {
        if (!showing()) return;
        if (tray && gap === active) return closeTray();
        const on = screen();
        if (!on) return;
        active = gap;
        measure();
        const along = (p) => (horizontal() ? p.x : p.y);
        if (tray) return tray.aim(along(onScreen(gap)));
        const click = ++clicks;
        // From here on, so that a menu which opens before the answer can still stop it.
        if (openTray !== closeTray) openTray?.();
        openTray = closeTray;
        findPlace(on, (found) => {
            if (click !== clicks || tray || active !== gap || !gap.get_parent()) return;
            place = found;
            tray = new Tray({
                app, LayerShell, still, screen: on, bar: () => ({ ...origin(), ...depth() }), at: along(onScreen(gap)),
                edge: trayEdge(on),
                parts: parts(),
                onPick: pick,
                onEscape: closeTray,
                onDone: () => {
                    closeTray();
                    endEditMode();
                },
            });
        });
    }

    function closeTray() {
        if (openTray === closeTray) openTray = null;
        if (!tray && !active) return;
        tray?.close();
        tray = null;
        active = null;
        measure();
    }

    function pick(id) {
        const gap = active ?? gaps[gaps.length - 1];
        if (!gap || !tray) return;
        const from = tray; // a change of the bar's place, read along with the new part, closes it
        const slot = gap._slot;
        const spacer = id === SPACER;
        const across = horizontal();
        if (!spacer) {
            // The tray can be older than a change from elsewhere.
            const now = host.listExtensions().find((e) => e.uuid === id);
            if (!now || now.enabled || rooms.has(id)) return tray.refresh(parts());
            if (now.quarantined) host.clearQuarantine(id);
        }
        const item = spacer ? { type: 'spacer', grow: !packed, size: 32 } : { type: 'extension', uuid: id };
        const at = positionOf(gap);
        const order = sequence(slot);
        const before = new Set(gaps);
        let r = null;
        if (!spacer) {
            const { widget } = partPicture(id);
            const room = new Room(across);
            room._key = `ext:${id}`;
            r = { room, slot, landed: false, shown: false };
            rooms.set(id, r);
            slots[slot].insert_child_after(room, gap);
            const guessed = widget.measure(across ? Gtk.Orientation.HORIZONTAL : Gtk.Orientation.VERTICAL, -1)[1];
            motion.spring(room.spring.go(Math.max(thickness() - 8, guessed), ROOM_WAIT), (v) => grow(r, v));
        }
        let items = getItems();
        const settings = spacer ? null : firstSettings(id);
        if (settings && !items.find((it) => it?.uuid === id)?.settings) items = upsertExt(items, id, { settings });
        if (!apply(insertAt(items, order, slot, at, item))) {
            if (r) dropRoom(r.room);
            rooms.delete(id);
            sync();
            return;
        }
        // The next part goes behind this one.
        const follow = gaps.find((g) => !before.has(g)) ?? gaps[gaps.indexOf(gap) + 1] ?? gap;
        const goal = () => {
            if (r && r.shown) return onScreen(host.extensionWidget(id) ?? r.room);
            return onScreen(r ? r.room : follow);
        };
        const landed = () => {
            if (r) {
                r.landed = true;
                show(id, r);
                // An extension that does not load gives its room back.
                GLib.timeout_add(GLib.PRIORITY_DEFAULT, 5000, () => {
                    if (rooms.get(id) === r && !r.shown) giveUp(id, r);
                    return GLib.SOURCE_REMOVE;
                });
            }
            if (tray === from) {
                if (active === gap && gaps.includes(follow)) active = follow;
                measure();
                tray.keepAway();
            }
        };
        if (tray !== from) return landed();
        tray.fly(id, { target: goal, size: thickness(), landed, ready: () => !r || r.shown });
    }

    // --- a part arrives -------------------------------------------------------

    // A room is as long as its spring says, less the part once that shows.
    function grow(r, v = r.room.spring.value) {
        r.room.length = v - (r.base ?? 0);
    }

    // The extension has loaded. It stays out of sight until its picture is there.
    function arrive(uuid, r) {
        const widget = host.extensionWidget(uuid);
        if (!widget || r.widget === widget) return;
        r.widget = widget;
        r.wanted = widget.get_visible();
        if (r.wanted) {
            const along = horizontal() ? Gtk.Orientation.HORIZONTAL : Gtk.Orientation.VERTICAL;
            const length = widget.measure(along, -1)[1];
            motion.spring(r.room.spring.go(length, r.room.spring.wait), (v) => grow(r, v));
        }
        if (r.landed) show(uuid, r);
        else widget.set_visible(false);
    }

    function show(uuid, r) {
        if (!r.widget || r.shown) return;
        r.shown = true;
        const { widget } = r;
        if (r.wanted) {
            widget.set_visible(true);
            // It may have filled itself since it loaded, and be longer or shorter now.
            r.base = widget.measure(horizontal() ? Gtk.Orientation.HORIZONTAL : Gtk.Orientation.VERTICAL, -1)[1];
            motion.spring(r.room.spring.go(r.base), (v) => grow(r, v));
            widget.set_opacity(0);
            motion.timed(0.08, (t) => widget.set_opacity(t / 0.08), () => widget.set_opacity(1));
            ring(widget);
        }
        motion.run(() => {
            if (rooms.get(uuid) !== r) return false;
            if (!r.room.spring.resting && r.wanted) return true;
            GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
                if (rooms.get(uuid) !== r) return GLib.SOURCE_REMOVE;
                rooms.delete(uuid);
                dropRoom(r.room);
                sync();
                tray?.keepAway();
                return GLib.SOURCE_REMOVE;
            });
            return false;
        });
    }

    function giveUp(uuid, r) {
        log(`workspace-bar: ${uuid} did not load, so its room in the bar closes`);
        motion.spring(r.room.spring.go(0), (v) => grow(r, v));
        r.shown = true;
        r.wanted = true;
        motion.run(() => {
            if (!r.room.spring.resting) return true;
            rooms.delete(uuid);
            dropRoom(r.room);
            sync();
            return false;
        });
    }

    /** A ring in the accent that opens around what just landed, and goes. */
    function ring(widget) {
        const box = new Gtk.Box();
        box.add_css_class('bar-ring');
        motion.timed(0.3, (t) => {
            const v = t / 0.3;
            const out = 10 * (1 - (1 - v) ** 3);
            const p = middleOf(widget);
            if (!p || widget.get_width() < 2) return; // not laid out yet
            const [w, h] = [widget.get_width(), Math.min(widget.get_height(), thickness() - 10)];
            const wide = horizontal() ? [w, h] : [Math.min(w, thickness() - 10), widget.get_height()];
            fx.put(box, { ...p, width: Math.round(wide[0] + out), height: Math.round(wide[1] + out) });
            box.set_opacity(0.6 * (1 - v) ** 1.5);
        }, () => fx.take(box));
    }

    /** One light over the whole bar, when the editing is done. */
    function light() {
        const [w, h] = [overlay.get_width(), overlay.get_height()];
        if (still || w <= 0 || h <= 0) return;
        const clip = new Stage(w, h);
        clip.set_overflow(Gtk.Overflow.HIDDEN);
        const round = slots.start.get_parent().get_css_classes().find((c) => c.startsWith('bar-radius-'));
        if (round) clip.add_css_class(round);
        const beam = new Gtk.Box();
        beam.add_css_class('bar-light');
        const across = horizontal();
        if (!across) beam.add_css_class('vertical');
        const wide = 160;
        clip.put(beam, { x: -wide, y: h / 2, width: across ? wide : w, height: across ? h : wide });
        motion.timed(0.45, (t) => {
            const v = 1 - (1 - t / 0.45) ** 2;
            const [ww, hh] = [overlay.get_width(), overlay.get_height()];
            fx.put(clip, { x: ww / 2, y: hh / 2, width: ww, height: hh });
            const at = -wide / 2 + ((across ? ww : hh) + wide) * v;
            clip.put(beam, across ? { x: at, y: hh / 2, height: hh } : { x: ww / 2, y: at, width: ww });
            beam.set_opacity(Math.sin(Math.PI * v));
        }, () => {
            fx.take(clip);
            clip.clear();
        });
    }

    // --- outside --------------------------------------------------------------

    /** Opens the tray for the gap next to a click on the bar. */
    function openAt(x, y) {
        const across = horizontal();
        let best = null;
        for (const gap of gaps) {
            const p = middleOf(gap);
            const far = p ? Math.abs(across ? p.x - x : p.y - y) : Infinity;
            if (!best || far < best.far) best = { gap, far };
        }
        if (best && !(tray && best.gap === active)) use(best.gap);
    }


    // A part from another bar was dropped behind `gap`.
    function receive(part, gap, from) {
        const { uuid } = part;
        const slot = gap._slot;
        const at = positionOf(gap);
        const order = sequence(slot);
        const room = carry.giveSpace();
        room._carry = false;
        room._key = `ext:${uuid}`;
        const r = { room, slot, landed: false, shown: false };
        rooms.set(uuid, r);
        const theirs = part.from.bar;
        const settings = theirs.getItems().find((it) => it?.uuid === uuid)?.settings;
        const items = settings ? upsertExt(getItems(), uuid, { settings }) : getItems();
        if (!apply(insertAt(items, order, slot, at, { type: 'extension', uuid }))) {
            rooms.delete(uuid);
            dropRoom(room);
            sync();
            part.from.back();
            return;
        }
        const entry = theirs.host.listExtensions().find((e) => e.uuid === uuid);
        const moved = entry && theirs.apply(extHide(theirs.getItems(), entry));
        if (moved) {
            part.from.done();
            theirs.sync();
        } else {
            part.from.back(); // it is on both bars, which the user can see and change
        }
        carry.glide(part, from, () => middleOf(r.widget && r.shown ? r.widget : r.room), () => {
            r.landed = true;
            show(uuid, r);
            GLib.timeout_add(GLib.PRIORITY_DEFAULT, 5000, () => {
                if (rooms.get(uuid) === r && !r.shown) giveUp(uuid, r);
                return GLib.SOURCE_REMOVE;
            });
        });
    }

    const carry = attachCarry({
        overlay, fx, slots, packed, motion, host, getBarCfg, getItems, apply,
        horizontal, thickness, showing, middleOf, partAt, positionOf, sequence, sync, measure, ring, receive,
        gaps: () => gaps,
        arriving: (uuid) => rooms.has(uuid),
        /** The part is at the pointer: no plus sign behind it, and no stand-in. */
        lifted(uuid) {
            const ghost = ghosts.get(uuid);
            if (ghost) dropRoom(ghost);
            ghosts.delete(uuid);
            measure();
        },
    });

    const stopWatching = onEditMode(() => {
        const on = inEditMode();
        if (!on) {
            closeTray();
            light();
        }
        sync();
    });

    return {
        sync,
        openAt,
        closeTray,
        partAt,
        removeSpacerAt(index) {
            removingSpacer = index;
            try {
                return apply(removeSpacer(getItems(), index));
            } finally {
                removingSpacer = null;
            }
        },
        /**
         * Opens a menu for the point (x, y) of the bar in front of the tray. False when this bar
         * has no tray, or only a guess where on the screen it is. A tray that could lie over the
         * menu closes then, also one of another bar.
         */
        openMenu(pop, x, y) {
            if (!tray || place.guessed) {
                openTray?.();
                return false;
            }
            const o = origin();
            tray.openMenu(pop, { x: o.x + x, y: o.y + y });
            return true;
        },
        destroy() {
            gone = true;
            stopWatching();
            carry.destroy();
            if (openTray === closeTray) openTray = null;
            const last = tray;
            tray = null;
            last?.destroy();
            motion.stop();
            for (const [, r] of rooms) dropRoom(r.room);
            rooms.clear();
            unseat();
            fx.clear();
        },
    };
}
