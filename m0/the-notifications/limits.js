// Size and rate limits for what an app hands the notification daemon.
//
// Notify is public: any app on the session bus, and every Flatpak granted the
// fd.o name, can call it as often as it likes with strings as long as a D-Bus
// message allows. Everything a caller sends that the daemon keeps (50 history
// entries, served as JSON to the bar on every change) is cut to a fixed size
// here, and each caller gets a token bucket. No GTK, so the tests can load this
// file headless.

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
export const MAX_BODY_WORK = 16 * 1024;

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

// The body without `<...>` tags, at most `max` code units. A linear scan in
// place of a regex: `/<[^>]*>/g` over a body full of `<` with no `>` rescans to
// the end from every `<`, which is quadratic in the body length. A `<` with no
// closing `>` after it is kept as text, which is what the old regex did. The
// input is cut to MAX_BODY_WORK first, so the work per call is bounded too.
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

// One token bucket: `burst` at once, `perSecond` back each second. take() is
// true when a token was available (and takes it).
export class TokenBucket {
    constructor({ burst, perSecond, now = () => Date.now() }) {
        this.burst = burst;
        this.perSecond = perSecond;
        this.now = now;
        this.tokens = burst;
        this.at = now();
    }

    take() {
        const t = this.now();
        this.tokens = Math.min(this.burst, this.tokens + ((t - this.at) / 1000) * this.perSecond);
        this.at = t;
        if (this.tokens < 1) return false;
        this.tokens -= 1;
        return true;
    }
}

// A token bucket per bus sender. Each Notify takes one token; a sender gets
// `burst` at once and `perSecond` back each second. The map of senders is
// bounded: past `maxSenders`, the oldest entries go first, starting with
// those whose buckets have refilled (forgetting a full bucket changes nothing).
// The daemon keys it by app id for sandboxed callers, so they cannot get a
// fresh bucket. A host caller is keyed by connection and can open another, so
// the daemon also limits the expensive part for host callers, showing their
// notifications, with TokenBuckets for the whole session.
export class SenderRateLimiter {
    constructor({ burst = 20, perSecond = 4, maxSenders = 256, now = () => Date.now() } = {}) {
        this.burst = burst;
        this.perSecond = perSecond;
        this.maxSenders = maxSenders;
        this.now = now;
        this.buckets = new Map(); // sender -> {tokens, at}
    }

    // True when `sender` may post now (and takes the token); false when it is
    // over its rate.
    take(sender) {
        const t = this.now();
        let b = this.buckets.get(sender);
        if (b) {
            b.tokens = Math.min(this.burst, b.tokens + ((t - b.at) / 1000) * this.perSecond);
            b.at = t;
        } else {
            this._makeRoom(t);
            b = { tokens: this.burst, at: t };
            this.buckets.set(sender, b);
        }
        if (b.tokens < 1) return false;
        b.tokens -= 1;
        return true;
    }

    _makeRoom(t) {
        if (this.buckets.size < this.maxSenders) return;
        for (const [k, b] of this.buckets) {
            if (b.tokens + ((t - b.at) / 1000) * this.perSecond >= this.burst) this.buckets.delete(k);
        }
        // Still full: every sender is mid-burst. Forget the oldest; at worst that
        // sender gets one more burst.
        while (this.buckets.size >= this.maxSenders) {
            this.buckets.delete(this.buckets.keys().next().value);
        }
    }
}

// Whether an app had posted nothing for `quietMs` before this post. wasQuiet()
// records the post as it answers. At most `max` apps are remembered, the
// least recent forgotten first (a forgotten app counts as quiet).
export class QuietTracker {
    constructor({ quietMs, max = 256, now = () => Date.now() }) {
        this.quietMs = quietMs;
        this.max = max;
        this.now = now;
        this.last = new Map(); // key -> ms of its last post, least recent first
    }

    wasQuiet(key) {
        const t = this.now();
        const prev = this.last.get(key);
        this.last.delete(key);
        this.last.set(key, t);
        while (this.last.size > this.max) this.last.delete(this.last.keys().next().value);
        return prev === undefined || t - prev >= this.quietMs;
    }
}

// How to show a notification the daemon has accepted: 'full' (toast, image,
// sound), 'plain' (toast with the generic icon and no sound) or 'none' (kept
// in history only). Critical ones always get 'full', even under Do Not
// Disturb. A Flatpak's or snap's (`sandboxed`) are shown in full: its own
// rate limit, per app id, is the bound. Host and unknown callers' take a token
// from `display`, or from `quietBudget` when their app was quiet; an update to
// a toast on screen is shown plain when both are spent. The daemon's comment above its rate limits describes the
// model.
export function chooseDisplay({ dnd, critical, sandboxed, onScreen, quiet }, display, quietBudget) {
    if (critical) return 'full';
    if (dnd) return 'none';
    if (sandboxed) return 'full';
    if (display.take()) return 'full';
    if (onScreen) return 'plain';
    if (quiet && quietBudget.take()) return 'full';
    return 'none';
}
