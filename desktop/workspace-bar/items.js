// items.js — pure items[] transforms shared by the popup editor (editor.js) and the
// in-bar editing chrome (inbar.js). items[] is the config's placed-widget list (see
// config.js resolveItems): extension overrides {type:'extension', uuid, slot?, order?,
// enabled} interleaved with spacers {type:'spacer', slot, order, grow, size}.
//
// Everything here is additive-safe: an extension with NO items[] entry auto-mounts at its
// manifest position, so transforms UPSERT overrides rather than assuming an entry exists.
// Pure JS (no gi imports) so it's unit-testable headlessly — tests/items.test.js.

// Upsert an extension override by uuid (preserve its other fields + all spacers/other items).
export function upsertExt(items, uuid, changes) {
    let found = false;
    const next = items.map((it) => {
        if (it && it.type !== 'spacer' && it.uuid === uuid) {
            found = true;
            return { ...it, type: 'extension', uuid, ...changes };
        }
        return it;
    });
    if (!found) next.push({ type: 'extension', uuid, ...changes });
    return next;
}

// --- catalog-based transforms (catalog = host.listExtensions(); extensions only) --------

const inSlot = (catalog, slot) =>
    catalog
        .filter((x) => x.enabled && x.currentSlot === slot)
        .sort((a, b) => (a.currentOrder ?? 0) - (b.currentOrder ?? 0));

// Move an extension to the END of another slot; null when it's already there (no-op).
// "End" means past EVERYTHING in the target slot: its extensions (the catalog) AND its
// spacers (items[] — the catalog can't see those), else a trailing grow-spacer would
// still sit visually after the "moved to the end" extension.
export function extMoveToSlot(items, catalog, e, slot) {
    if (slot === e.currentSlot) return null;
    const spacerMax = items.reduce(
        (m, it) => (it && it.type === 'spacer' && it.slot === slot ? Math.max(m, it.order ?? 0) : m),
        0
    );
    const maxO = inSlot(catalog, slot).reduce((m, x) => Math.max(m, x.currentOrder ?? 0), spacerMax);
    return upsertExt(items, e.uuid, { slot, order: maxO + 10 });
}

// Swap an extension with its slot neighbour (dir = ±1, extensions only — spacers are not
// neighbours here; use reorderSeq for the mixed sequence). Materializes explicit orders for
// the whole slot so the swap is unambiguous — that pins the slot's current arrangement on
// Save, which is intended: you're deliberately arranging that slot. Null when at the end.
export function extReorder(items, catalog, e, dir) {
    const sibs = inSlot(catalog, e.currentSlot);
    const i = sibs.findIndex((x) => x.uuid === e.uuid);
    const j = i + dir;
    if (i < 0 || j < 0 || j >= sibs.length) return null;
    [sibs[i], sibs[j]] = [sibs[j], sibs[i]];
    let out = items;
    sibs.forEach((x, idx) => {
        out = upsertExt(out, x.uuid, { slot: e.currentSlot, order: (idx + 1) * 10 });
    });
    return out;
}

// Hide = enabled:false tombstone that REMEMBERS where the extension was, so re-adding it
// restores its place. Show re-enables (position fields on the tombstone still apply).
export function extHide(items, e) {
    return upsertExt(items, e.uuid, { slot: e.currentSlot, order: e.currentOrder, enabled: false });
}
export function extShow(items, e) {
    return upsertExt(items, e.uuid, { enabled: true });
}

// --- sequence-based transforms (seq = host.slotSequence(slot); extensions AND spacers) ---
//
// A seq entry references config content in VISUAL order: {kind:'extension', uuid} |
// {kind:'spacer', spacerIndex} | {kind:'new', item}. spacerIndex = index among the
// spacer-type entries of items[] — the host mounts spacers in items[] array order, so the
// nth mounted spacer IS the nth spacer item (stable without ids).

// Rewrite `slot` so its content is exactly `seq`: every entry gets an explicit (i+1)*10
// order (same slot-pinning trade-off as extReorder). A {kind:'new'} entry places a
// not-yet-mounted item: a fresh spacer object is appended; an extension is upserted
// (re-enabling its tombstone if it has one — never a duplicate entry).
export function materializeSeq(items, seq, slot) {
    const spacerAt = [];
    items.forEach((it, i) => {
        if (it && it.type === 'spacer') spacerAt.push(i);
    });
    const seqUuids = new Set();
    for (const s of seq) {
        if (s.kind === 'extension') seqUuids.add(s.uuid);
        else if (s.kind === 'new' && s.item.type !== 'spacer') seqUuids.add(s.item.uuid);
    }
    let out = items.slice();
    seq.forEach((s, i) => {
        const order = (i + 1) * 10;
        if (s.kind === 'extension') {
            out = upsertExt(out, s.uuid, { slot, order });
        } else if (s.kind === 'spacer') {
            const ii = spacerAt[s.spacerIndex];
            if (ii !== undefined) out[ii] = { ...out[ii], slot, order };
            // A stale index (content changed under the caller) skips that entry rather
            // than corrupting a neighbour — loudly, so a repro is traceable.
            else console.warn(`items: seq references spacer ${s.spacerIndex} but items[] has fewer`);
        } else if (s.kind === 'new') {
            if (s.item.type === 'spacer') out.push({ ...s.item, slot, order });
            else out = upsertExt(out, s.item.uuid, { slot, order, enabled: true });
        }
    });
    // seq covers only MOUNTED content. An enabled same-slot override whose extension
    // hasn't mounted yet (import still in flight, or a failed load pending a retry)
    // keeps a stale order that could later drop it into the middle of the arrangement
    // just made — rebase those to AFTER the arranged content instead.
    let tail = (seq.length + 1) * 10;
    out = out.map((it) => {
        if (!it || it.type === 'spacer' || it.enabled === false) return it;
        if (it.slot !== slot || seqUuids.has(it.uuid)) return it;
        const order = tail;
        tail += 10;
        return { ...it, order };
    });
    return out;
}

// Insert `item` into `slot` at visual position `at` (0 = before everything).
export function insertAt(items, seq, slot, at, item) {
    const s2 = seq.slice(0, at).concat([{ kind: 'new', item }], seq.slice(at));
    return materializeSeq(items, s2, slot);
}

// Move an extension to visual position `at` of `slot`, counted without the extension itself.
export function moveTo(items, seq, slot, at, uuid) {
    const rest = seq.filter((s) => s.uuid !== uuid);
    return materializeSeq(items, [...rest.slice(0, at), { kind: 'extension', uuid }, ...rest.slice(at)], slot);
}

// Move the seq entry at `from` one step (dir = ±1) within its slot; null when it can't.
export function reorderSeq(items, seq, slot, from, dir) {
    const to = from + dir;
    if (from < 0 || from >= seq.length || to < 0 || to >= seq.length) return null;
    const s2 = seq.slice();
    const [m] = s2.splice(from, 1);
    s2.splice(to, 0, m);
    return materializeSeq(items, s2, slot);
}

// Remove / patch the nth spacer (n = index among spacer-type entries, array order).
export function removeSpacer(items, spacerIndex) {
    let n = -1;
    return items.filter((it) => (it && it.type === 'spacer' ? ++n !== spacerIndex : true));
}
export function patchSpacer(items, spacerIndex, changes) {
    let n = -1;
    return items.map((it) =>
        it && it.type === 'spacer' && ++n === spacerIndex ? { ...it, ...changes } : it
    );
}

// An explicit placement, including the editor's enabled:false entry, wins.
// Keep this default out of the config that the editor writes.
export function barPlacements(bar) {
    const items = bar.items || [];
    const uuid = 'agent-workspaces@workspace';
    if (bar.edge !== 'top' || bar.mode === 'dock' || bar.reveal === 'overview'
        || items.some(item => item?.uuid === uuid)) return items;
    return [...items, { uuid, slot: 'start', order: 10 }];
}
