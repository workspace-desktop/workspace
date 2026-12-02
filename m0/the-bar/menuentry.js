// The display fields of a bar menu entry, checked for type (no gi imports, so the
// node tests can load it). Entries come from extension code: anything that is not
// the expected type is ignored.

// The most choices one entry can list; more than this belongs in Settings.
export const MAX_CHOICES = 12;

// The display fields of an extension's menu entry:
// - `label`: a string (anything else shows as '').
// - `value`: a non-empty string, the current setting shown dimmed on the right.
// - `checked`: a boolean, for an on/off entry (drawn as a small switch).
// - `choices`: a list of { label, selected } for an entry that picks one of
//   several values; the menu expands it in place. Entries without a string label
//   are dropped, and at most MAX_CHOICES are kept.
export function normalizeEntry(item) {
    const label = typeof item?.label === 'string' ? item.label : '';
    const value = typeof item?.value === 'string' && item.value !== '' ? item.value : null;
    const checked = typeof item?.checked === 'boolean' ? item.checked : null;
    let choices = null;
    if (Array.isArray(item?.choices)) {
        choices = item.choices
            .filter((c) => c && typeof c.label === 'string')
            .slice(0, MAX_CHOICES)
            .map((c) => ({ label: c.label, selected: c.selected === true }));
        if (!choices.length) choices = null;
    }
    return { label, value, checked, choices };
}
