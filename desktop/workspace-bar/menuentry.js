// The fields of a bar menu entry, checked for type (no gi imports, so the node
// tests can load it). Entries come from extension code, so every field is read
// once, checked, and copied into a plain object; anything else is ignored.

// The most entries one extension adds to a menu, and the most choices one entry
// lists. Only that many are looked at, however long the array is. The entry cap is
// high because the tray flattens an app's whole menu into entries (a network applet
// lists every connection); it only stops a runaway array.
export const MAX_ENTRIES = 512;
export const MAX_CHOICES = 12;

// Read one property. A throwing getter counts as missing.
function read(obj, key) {
    try {
        return obj?.[key];
    } catch (e) {
        return undefined;
    }
}

function choicesOf(raw) {
    if (!Array.isArray(raw)) return null;
    const list = [];
    for (let i = 0; i < raw.length && i < MAX_CHOICES; i++) {
        const c = read(raw, i);
        const label = read(c, 'label');
        const activate = read(c, 'activate');
        if (typeof label !== 'string' || typeof activate !== 'function') continue;
        list.push({ label, selected: read(c, 'selected') === true, activate: activate.bind(c) });
    }
    return list.length ? list : null;
}

// A plain-object copy of an extension's contextMenu() result: at most MAX_ENTRIES
// entries, each with a string label and either its own activate or usable choices.
// activate functions are bound to their own object, so plain methods keep working.
//   { label, id, value, checked, choices, activate }
export function snapshotEntries(items) {
    if (!Array.isArray(items)) return [];
    const out = [];
    for (let i = 0; i < items.length && i < MAX_ENTRIES; i++) {
        const it = read(items, i);
        if (!it) continue;
        const label = read(it, 'label');
        if (typeof label !== 'string') continue;
        const activate = read(it, 'activate');
        const choices = choicesOf(read(it, 'choices'));
        if (!choices && typeof activate !== 'function') continue;
        const id = read(it, 'id');
        const value = read(it, 'value');
        const checked = read(it, 'checked');
        out.push({
            label,
            // Optional stable identity, for callers that re-resolve an entry later.
            // A label is not an identity: every app's entry is called "Pin to Dock".
            id: typeof id === 'string' ? id : null,
            value: typeof value === 'string' && value !== '' ? value : null,
            checked: typeof checked === 'boolean' ? checked : null,
            choices,
            activate: typeof activate === 'function' ? activate.bind(it) : () => {},
        });
    }
    return out;
}

// The display fields of an entry (a snapshot, or a literal from the bar's own
// code): label, value, checked, and choices as { label, selected }, index for
// index with the entry's own list so a click maps back to the same choice.
export function normalizeEntry(item) {
    const label = typeof item?.label === 'string' ? item.label : '';
    const value = typeof item?.value === 'string' && item.value !== '' ? item.value : null;
    const checked = typeof item?.checked === 'boolean' ? item.checked : null;
    let choices = null;
    if (Array.isArray(item?.choices) && item.choices.length) {
        choices = item.choices.slice(0, MAX_CHOICES).map((c) => ({
            label: typeof c?.label === 'string' ? c.label : '',
            selected: c?.selected === true,
        }));
    }
    return { label, value, checked, choices };
}

// The entry of a new contextMenu() result that `item`, shown at place `i`, stands
// for, or null. Matched on the entry's own id when it has one, because a label is
// not an identity. Every app's entry in the taskbar is called "Pin to Dock", so if
// the icons re-rendered while the menu sat open (a window opening is enough),
// place `i` could belong to a different app whose entry passes a label check, and
// the click would pin an app the user never picked. An entry with an id may have
// moved, because one above it came or went.
export function entryNow(entries, item, i) {
    const fresh = item.id ? entries.find((e) => e.id === item.id) : entries[i];
    if (!fresh || (!item.id && (fresh.id || fresh.label !== item.label))) return null;
    // A setting that changed while the menu sat open (another program wrote it)
    // must not be flipped the other way from what the menu showed.
    return fresh.checked === item.checked && fresh.value === item.value ? fresh : null;
}
