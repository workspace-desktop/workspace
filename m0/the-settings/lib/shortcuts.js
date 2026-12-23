const ALIASES = { control: 'ctrl', logo: 'super', win: 'super', cmd: 'super', meta: 'super' };

// Built-in overrides keep their original config keys. Custom entries keep
// their actions when another binding takes their key.
export function canonical(key) {
    if (!key || key === 'none') return '';
    const parts = key.split('+').map(p => p.trim().toLowerCase());
    const sym = parts.pop();
    const mods = [...new Set(parts.map(m => ALIASES[m] ?? m))].sort();
    return [...mods, sym].join('+');
}

export function bindings(defaults, cfg) {
    const rows = defaults.map(([id, name, fallback]) => ({
        id, name, fallback, key: typeof cfg[id] === 'string' ? cfg[id] : fallback,
    }));
    for (const [index, item] of (cfg.custom ?? []).entries()) {
        if (typeof item?.name === 'string' && typeof item.key === 'string')
            rows.push({ ...item, id: index });
    }
    return rows;
}

export function conflicts(rows, id, key) {
    const chord = canonical(key);
    return chord ? rows.filter(r => r.id !== id && canonical(r.key) === chord) : [];
}

export function change(cfg, id, item, replace = []) {
    const next = { ...cfg, custom: [...(cfg.custom ?? [])] };
    for (const other of replace) {
        if (typeof other.id === 'string') next[other.id] = '';
        else next.custom[other.id] = { ...next.custom[other.id], key: '' };
    }
    if (typeof id === 'string') next[id] = item.key;
    else if (item === null) next.custom.splice(id, 1);
    else if (id === null) next.custom.push(item);
    else next.custom[id] = item;
    return next;
}

export function reset(defaults, cfg) {
    const next = { ...cfg };
    for (const [id] of defaults) delete next[id];
    const keys = new Set(defaults.map(d => canonical(d[2])));
    if (cfg.custom) next.custom = cfg.custom.map(item =>
        typeof item?.key === 'string' && keys.has(canonical(item.key)) ? { ...item, key: '' } : item);
    return next;
}

// GDK exposes the XKB level even when it omits Mod5 from the modifier mask.
export function checkShortcutLevel(level, altGrPressed) {
    if (altGrPressed || level >= 2)
        throw new Error('Shortcuts cannot use AltGr. Release AltGr and try again.');
}
