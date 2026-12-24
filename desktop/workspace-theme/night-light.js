// Night light settings (`nightLight` in config.json) and the words the UI
// shows for the Core's state. No gi imports: node and gjs both load this
// file. The Core reads the same keys (workspace-core/src/nightlight.rs) and keeps
// the screens' colour; night-light-io.js writes the config and talks to the
// Core.

/** The warmth slider's range and the default, in kelvin. */
export const WARMTH = { min: 2500, max: 6000, step: 100, default: 4000 };
/** Minimum gap between live preview commits, matching the Core's FADE_STEP. */
export const PREVIEW_STEP_MS = 200;
/** What the Core clamps a config value to. */
const CORE_RANGE = { min: 1700, max: 6500 };
export const SCHEDULES = ['sunset', 'manual', 'always'];
const DEFAULT_FROM = '20:00';
const DEFAULT_TO = '07:00';

/** "HH:MM" (24 hour) or null. Accepts "7:05". */
export function parseTime(s) {
    if (typeof s !== 'string') return null;
    const m = s.trim().match(/^(\d{1,2}):(\d{2})$/);
    if (!m) return null;
    const h = Number(m[1]);
    const min = Number(m[2]);
    if (h > 23 || min > 59) return null;
    return `${String(h).padStart(2, '0')}:${m[2]}`;
}

/** `nightLight` with every key valid, the same rules the Core applies. */
export function normalizeNightLight(raw) {
    const n = raw && typeof raw === 'object' && !Array.isArray(raw) ? raw : {};
    const t = Number.isFinite(n.temperature)
        ? Math.min(CORE_RANGE.max, Math.max(CORE_RANGE.min, Math.round(n.temperature)))
        : WARMTH.default;
    return {
        enabled: n.enabled === true,
        temperature: t,
        schedule: SCHEDULES.includes(n.schedule) ? n.schedule : 'sunset',
        from: parseTime(n.from) ?? DEFAULT_FROM,
        to: parseTime(n.to) ?? DEFAULT_TO,
    };
}

/**
 * `raw` with `patch` merged in. Keys the patch does not name stay as they
 * are, unknown ones included; patched keys are checked and normalized.
 */
export function mergeNightLight(raw, patch) {
    const base = raw && typeof raw === 'object' && !Array.isArray(raw) ? { ...raw } : {};
    const p = patch && typeof patch === 'object' ? patch : {};
    if ('enabled' in p) base.enabled = p.enabled === true;
    if ('temperature' in p && Number.isFinite(p.temperature)) {
        base.temperature = Math.min(CORE_RANGE.max, Math.max(CORE_RANGE.min, Math.round(p.temperature)));
    }
    if ('schedule' in p && SCHEDULES.includes(p.schedule)) base.schedule = p.schedule;
    for (const k of ['from', 'to']) {
        if (k in p) {
            const t = parseTime(p[k]);
            if (t) base[k] = t;
        }
    }
    return base;
}

/** The Core's `NightLight` property, parsed, or null. */
export function parseState(json) {
    try {
        const s = JSON.parse(json);
        return s && typeof s === 'object' && 'enabled' in s ? s : null;
    } catch (e) {
        return null;
    }
}

/**
 * The line under "Night light" in quick settings: when it is on until, or
 * when it starts. Empty while it is off.
 */
export function statusText(state) {
    if (!state || !state.enabled) return '';
    if (state.supported === false) return 'Not supported by these screens';
    if (state.warm) {
        if (state.schedule === 'always' || !state.nextChange) return 'On';
        return `On until ${state.nextChange}`;
    }
    if (state.polar === 'day') return 'The sun does not set today';
    return state.nextChange ? `Starts at ${state.nextChange}` : 'Waiting for the schedule';
}

/** The line under the schedule in quick settings and Settings. */
export function scheduleText(state) {
    if (!state) return '';
    if (state.schedule === 'always') return 'On all day while night light is on.';
    if (state.schedule === 'manual') return `From ${state.from} to ${state.to}.`;
    if (state.usingManualTimes || !state.located) {
        const zone = state.zone ? `${state.zone} has` : 'This time zone has';
        return `${zone} no location, so night light uses ${state.from} to ${state.to}.`;
    }
    const where = state.zone ? ` (estimated for ${state.zone})` : '';
    if (state.polar === 'night') return `The sun does not rise today${where}.`;
    if (state.polar === 'day') return `The sun does not set today${where}.`;
    if (state.sunset && state.sunrise) return `Sunset ${state.sunset}, sunrise ${state.sunrise}${where}.`;
    return '';
}
