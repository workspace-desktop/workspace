// Size limits for what an app hands the notification daemon.
//
// Notify is public: any app on the session bus, and every Flatpak granted the
// fd.o name, can call it with strings as long as a D-Bus message allows.
// Everything a caller sends that the daemon keeps (50 history entries, served
// as JSON to the bar on every change) is cut to a fixed size here. No GTK, so
// the tests can load this file headless.

// Display caps, in UTF-16 code units (what String.length counts).
export const MAX_SUMMARY = 300;
export const MAX_BODY = 600;
export const MAX_APP_NAME = 64;
// An icon name or path longer than this is dropped, not cut: a truncated path
// names a different file.
export const MAX_ICON = 512;
export const MAX_ACTIONS = 8;
// How many [key, label] pairs are looked at, valid or not. A list of a million
// empty keys costs the same as a list of this many.
export const MAX_ACTION_PAIRS_EXAMINED = 32;
export const MAX_ACTION_LABEL = 64;
// An action key goes back to the app in ActionInvoked, so it must round-trip
// unchanged. A longer key drops the action instead of truncating it.
export const MAX_ACTION_KEY = 128;
// The body is cut to this before the tag strip runs, so the strip never sees
// more than this much of a message however large it was.
const MAX_BODY_WORK = 16 * 1024;

// `s` as a string of at most `max` code units. A cut that lands between the two
// halves of a surrogate pair drops the high half too, so the result never ends
// in half a character. Anything that is not a string becomes ''.
export function clampText(s, max) {
    if (typeof s !== 'string') return '';
    if (s.length <= max) return s;
    let end = max;
    const last = s.charCodeAt(end - 1);
    if (end > 0 && last >= 0xd800 && last <= 0xdbff) end -= 1;
    return s.slice(0, end);
}

const ENTITIES = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", '#39': "'" };

// The body without `<...>` tags and with its entities as characters, at most
// `max` code units. A linear scan for the tags in place of a regex:
// `/<[^>]*>/g` over a body full of `<` with no `>` rescans to the end from every
// `<`, which is quadratic in the body length. A `<` with no closing `>` after it
// is kept as text, which is what the old regex did. The input is cut to
// MAX_BODY_WORK first, so the work per call is bounded too.
// When that cut happened, an unclosed `<` is most likely a tag the cut went
// through, so the text from it on is dropped instead of shown as markup.
export function stripTags(body, max = MAX_BODY) {
    const s = clampText(body, MAX_BODY_WORK);
    const wasCut = typeof body === 'string' && body.length > s.length;
    let out = '';
    let i = 0;
    while (i < s.length && out.length < max) {
        const lt = s.indexOf('<', i);
        if (lt < 0) { out += s.slice(i); break; }
        out += s.slice(i, lt);
        const gt = s.indexOf('>', lt + 1);
        // No `>` anywhere after this `<`: nothing later can close a tag either.
        if (gt < 0) {
            if (!wasCut) out += s.slice(lt);
            break;
        }
        i = gt + 1;
    }
    out = out.replace(/&(amp|lt|gt|quot|apos|#39);/g, (_, name) => ENTITIES[name]);
    return clampText(out, max);
}

// An icon name or path, or '' when it is not a string or is too long to keep.
export function iconText(s) {
    return typeof s === 'string' && s.length <= MAX_ICON ? s : '';
}

// The fd.o action list ([key, label, key, label, ...]) as at most MAX_ACTIONS
// {key, label} pairs, taken from the first MAX_ACTION_PAIRS_EXAMINED pairs.
// Pairs with a non-string, empty or over-long key are skipped.
export function parseActions(list) {
    const acts = [];
    if (!Array.isArray(list)) return acts;
    const end = Math.min(list.length, MAX_ACTION_PAIRS_EXAMINED * 2);
    for (let i = 0; i + 1 < end && acts.length < MAX_ACTIONS; i += 2) {
        const key = list[i];
        const label = list[i + 1];
        if (typeof key !== 'string' || key.length === 0 || key.length > MAX_ACTION_KEY) continue;
        acts.push({ key, label: clampText(label, MAX_ACTION_LABEL) });
    }
    return acts;
}

// Notification ids: u32, never 0 (the spec reserves it, and the crash notice
// uses it internally). Counts up and wraps to 1, skipping any id `inUse` still
// reports, so a new notification can never take the id of one still on screen
// or in history. Only allocate() moves the counter; a client's replaces_id
// does not.
export class IdAllocator {
    constructor(start = 1) {
        this.next = start >= 1 && start <= 0xffffffff ? start : 1;
    }

    // `inUse(id)` returns true for an id that is taken. The daemon keeps a few
    // dozen ids at most, so this finds a free one within that many steps; the
    // step limit only guards against a caller that reports every id as taken.
    allocate(inUse) {
        for (let tries = 0; tries < 1_000_000; tries++) {
            const id = this.next;
            this.next = id >= 0xffffffff ? 1 : id + 1;
            if (!inUse(id)) return id;
        }
        throw new Error('no free notification id');
    }
}
