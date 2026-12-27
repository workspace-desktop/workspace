// What the tour remembers: rooms viewed, the sound switch, and what it has to put
// back if it dies in the middle of a lesson. Pure, the caller does the reading.

import { ROOMS } from './copy.js';

export const VERSION = 1;

const plain = (v) => !!v && typeof v === 'object' && !Array.isArray(v);

/** The saved state from `text`, or a fresh one. A broken or newer file never throws. */
export function parseState(text) {
    let raw = {};
    try {
        raw = JSON.parse(text ?? '{}');
    } catch (e) { /* a broken file is a fresh start */ }
    if (!plain(raw)) raw = {};
    const done = Array.isArray(raw.done) ? raw.done.filter((id, i, all) => typeof id === 'string' && all.indexOf(id) === i) : [];
    const { place } = raw;
    return {
        ...raw,
        // The practice workspace of a lesson that did not end: { ws, was, now, next }, layouts as in `undo`.
        place: plain(place) && Number.isInteger(place.ws) && typeof place.was === 'string' ? place : null,
        version: Number.isInteger(raw.version) && raw.version > VERSION ? raw.version : VERSION,
        done,
        muted: raw.muted === true,
        opened: raw.opened === true,
        soldOn: typeof raw.soldOn === 'string' ? raw.soldOn : null,
        undo: plain(raw.undo) ? Object.fromEntries(Object.entries(raw.undo).filter(([, v]) => plain(v) && 'was' in v)) : null,
    };
}

/**
 * Whether what a lesson did to a setting is still there to undo. `v` is its note and
 * `now` its value. After a crash (not `live`) any other value is somebody's newer choice.
 */
export const owed = (v, now, live) => now !== v.was && (live || now === v.now || ('next' in v && now === v.next));

/**
 * Whether the practice workspace still has to get its layout back. It holds practice
 * windows or nothing. With other windows it may be another workspace by now, because
 * the numbers move up when an empty one goes. Minimised ones do not count, as when it
 * was picked. A change that is still on its way counts at the end of a lesson.
 */
export function layoutOwed(place, layouts, windows, live) {
    const now = layouts[place.ws];
    const there = windows.filter((w) => w.workspace === place.ws && !w.states?.includes('minimized'));
    const coming = live && 'next' in place && place.next !== place.was;
    return now !== undefined && (coming || owed(place, now, live)) && (!there.length || there.some((w) => w.sample));
}

/** The note before the tour itself gives workspace `ws` the layout `next`. The practice windows may have a new number. */
export const aimed = (place, ws, layouts, next) => ({ ws, was: place.was, now: layouts[ws] ?? place.now, next });

/**
 * The notes for a lesson that changes `keys`, whose values now are value(key). What an
 * earlier lesson could not put back stays noted, with the value from before that one.
 * It is marked `left` until this lesson changes it too.
 */
export function noted(undo, keys, value) {
    const next = { ...undo };
    for (const k of keys) {
        const now = value(k);
        next[k] = undo?.[k] && owed(undo[k], now, false) ? { was: undo[k].was, now, left: true } : { was: now, now };
    }
    return next;
}

/** Which earlier changes this lesson has taken over. Only a theme can also set an accent. */
export function changedNotes(undo, key, before, after) {
    const keys = [key];
    // Choosing the same theme again can keep the accent of an earlier preview.
    const accent = undo?.accent;
    if (key === 'theme' && accent?.left && accent.next === after && (before !== after || owed(accent, before, false)))
        keys.push('accent');
    return keys.filter(k => undo?.[k]?.left);
}

/** The notes without what a lesson that has `keys` changed, or null when none are left. */
export function unnoted(undo, keys) {
    const left = Object.entries(undo ?? {}).filter(([k, v]) => v.left || !keys.includes(k));
    return left.length ? Object.fromEntries(left) : null;
}

/** The viewed rooms this build has. Others stay in the file for the build that knows them. */
export const viewed = (state) => new Set(state.done.filter((id) => ROOMS.includes(id)));

export function markViewed(state, id) {
    return state.done.includes(id) ? state : { ...state, done: [...state.done, id] };
}

/** The room to suggest after `id`: the next unviewed one in the agent's order. */
export function nextRoom(state, id) {
    const seen = viewed(state);
    const at = ROOMS.indexOf(id);
    const order = [...ROOMS.slice(at + 1), ...ROOMS.slice(0, at + 1)];
    return order.find((r) => r !== id && !seen.has(r)) ?? null;
}

/** 'Super+space' as 'Super + Space', 'Print' as 'Print Screen'. Null when nothing is set. */
export function keyLabel(binding) {
    if (typeof binding !== 'string' || !binding.trim() || binding === 'none') return null;
    if (!binding.includes('+') && binding.includes(' ')) return binding;
    const names = { print: 'Print Screen', return: 'Enter', above_tab: 'the key above Tab', escape: 'Esc', logo: 'Super', win: 'Super', cmd: 'Super', meta: 'Super' };
    return binding.split('+').map((k) => names[k.trim().toLowerCase()] ?? k.trim().replace(/^./, (c) => c.toUpperCase())).join(' + ');
}

const CORNERS = ['top-left', 'top-right', 'bottom-left', 'bottom-right'];

/** The corner of screen `name` that opens the overview, as 'top left', or null. Reads `hotCorner` like the Core. */
export function overviewCorner(cfg, name) {
    const hot = plain(cfg?.hotCorner) ? cfg.hotCorner : {};
    const own = plain(hot.screens) && name && plain(hot.screens[name]) ? hot.screens[name] : null;
    const corner = own
        ? CORNERS.find((c) => own[c] === 'overview')
        : ['overview', undefined].includes(hot.action) ? (CORNERS.includes(hot.corner) ? hot.corner : 'top-left') : null;
    return corner?.replace('-', ' ') ?? null;
}

/** Extensions on the bars that are switched on. */
export function barItems(cfg) {
    const bars = Array.isArray(cfg?.bars) ? cfg.bars.filter((b) => plain(b) && b.enabled !== false) : [];
    return new Set(bars.flatMap((b) => (Array.isArray(b.items) ? b.items : []).map((i) => i?.uuid)));
}
