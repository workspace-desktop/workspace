// The Dash's size settings in config.json (dash@workspace items[].settings
// width and height), read and written for the Extensions page.
//
// Pure: no gi imports, so the tests run it under node. The Dash itself reads
// the same keys through ctx.settings and resolves them with
// workspace-bar/dash-model.js dashSize().

import { DASH, DASH_LIMITS, formatLength, parseLength } from '../../workspace-bar/dash-model.js';

const DASH_UUID = 'dash@workspace';

// The default size, shown in the rows until the user sets one.
export const DASH_DEFAULT = Object.freeze({
    width: DASH.columns * DASH.tile + 2 * DASH.pad,
    height: DASH.height,
});

// What each unit's spin button allows, and the value a row shows when its
// unit is switched.
export const UNIT_RANGE = Object.freeze({
    width: { px: [DASH_LIMITS.minWidth, DASH_LIMITS.maxPx], '%': [20, 100] },
    height: { px: [DASH_LIMITS.minHeight, DASH_LIMITS.maxPx], '%': [20, 100] },
});
export const UNIT_DEFAULT = Object.freeze({
    width: { px: DASH_DEFAULT.width, '%': 60 },
    height: { px: DASH_DEFAULT.height, '%': 60 },
});

/** The enabled Dash items in a config, on every enabled bar. */
export function dashItems(cfg) {
    const out = [];
    for (const bar of Array.isArray(cfg?.bars) ? cfg.bars : []) {
        if (!bar || typeof bar !== 'object' || bar.enabled === false || !Array.isArray(bar.items)) continue;
        for (const it of bar.items) {
            if (it && typeof it === 'object' && it.uuid === DASH_UUID && it.enabled !== false) out.push(it);
        }
    }
    return out;
}

/**
 * The size the first Dash is set to, per axis: { value, unit, set, mixed },
 * with the default in px when that axis has no setting. `mixed` is true when
 * the Dashes on different bars are set to different values on that axis.
 */
export function readDashSize(cfg) {
    const items = dashItems(cfg);
    const axis = (key) => {
        const lengthOf = (it) => {
            const s = it?.settings;
            const len = parseLength(s && typeof s === 'object' && !Array.isArray(s) ? s[key] : undefined);
            return len ? { value: Math.round(len.value), unit: len.unit, set: true }
                : { value: DASH_DEFAULT[key], unit: 'px', set: false };
        };
        const first = lengthOf(items[0]);
        const differs = (l) => l.set !== first.set || l.value !== first.value || l.unit !== first.unit;
        return { ...first, mixed: items.slice(1).map(lengthOf).some(differs) };
    };
    return { width: axis('width'), height: axis('height') };
}

export const DASH_MIXED_NOTE = 'The Dashes on your bars have different sizes. A change here applies to all of them';

/** A size row's subtitle: the mixed note while that axis differs, else `plain`. */
export function dashSizeNote(axis, plain) {
    return axis?.mixed ? DASH_MIXED_NOTE : plain;
}

/**
 * Set one axis on every Dash (`unit` 'px' or '%'), or remove it with a null
 * value so the Dash uses its default. Edits `cfg` in place; false when no Dash
 * is placed.
 */
export function applyDashSize(cfg, key, value, unit) {
    if (key !== 'width' && key !== 'height') return false;
    const items = dashItems(cfg);
    if (!items.length) return false;
    for (const it of items) {
        const settings = it.settings && typeof it.settings === 'object' && !Array.isArray(it.settings)
            ? { ...it.settings } : {};
        if (value === null) delete settings[key];
        else settings[key] = formatLength(value, unit);
        it.settings = settings;
    }
    return true;
}
