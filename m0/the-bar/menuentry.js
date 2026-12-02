// The display fields of a bar menu entry, checked for type (no gi imports, so the
// node tests can load it). Entries come from extension code: anything that is not
// the expected type is ignored.

// The display fields of an extension's menu entry: the label and the text shown
// dimmed on the right. A non-string label becomes ''. `value` must be a non-empty
// string; `checked` must be a boolean and shows as "On" or "Off" when there is no
// value. Anything else is dropped.
export function normalizeEntry(item) {
    const label = typeof item?.label === 'string' ? item.label : '';
    let value = typeof item?.value === 'string' && item.value !== '' ? item.value : null;
    if (value === null && typeof item?.checked === 'boolean') value = item.checked ? 'On' : 'Off';
    return { label, value };
}

