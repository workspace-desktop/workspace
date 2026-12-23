// The `agent` section of config.json: which assistant Workspace asks, and the
// Magic Cursor. Pure, so Settings, the Magic Cursor and tests share it. The
// Core reads `magicCursor` with the same rules.

export const SENSITIVITIES = Object.freeze(['firm', 'low', 'standard', 'gentle', 'high']);

export const AGENT_DEFAULTS = Object.freeze({
    // An id from registry.js, or null: no AI entry point shows anywhere.
    default: null,
    // The Ollama model the `local` assistant uses. Empty until one is chosen.
    localModel: '',
    // Refuse every assistant that sends data to another computer.
    localOnly: false,
    magicCursor: Object.freeze({
        enabled: false,
        // Shake the mouse to start. The shortcut works either way.
        shake: true,
        // Circle something with the pointer to start, with the circle as the selection.
        circle: true,
        sensitivity: 'standard',
        // Circles and rectangles. Follows `sensitivity` while unset.
        shapeSensitivity: 'standard',
        strength: 'strong',
        waveShape: 'round',
        pauseInFullscreen: true,
    }),
});

const object = (v) => (v !== null && typeof v === 'object' && !Array.isArray(v) ? v : {});
const bool = (v, fallback) => (typeof v === 'boolean' ? v : fallback);

export const validAgentId = (v) => typeof v === 'string' && /^[a-z0-9][a-z0-9-]{0,31}$/.test(v);
export const validModel = (v) => typeof v === 'string' && /^[a-zA-Z0-9._:/-]{0,128}$/.test(v);

/** The `agent` section of `doc`, with defaults for missing or invalid fields. */
export function agentConfig(doc) {
    const raw = object(object(doc).agent);
    const cursor = object(raw.magicCursor);
    const d = AGENT_DEFAULTS;
    const sensitivity = SENSITIVITIES.includes(cursor.sensitivity) ? cursor.sensitivity : d.magicCursor.sensitivity;
    return {
        default: validAgentId(raw.default) ? raw.default : d.default,
        localModel: validModel(raw.localModel) ? raw.localModel : d.localModel,
        localOnly: bool(raw.localOnly, d.localOnly),
        magicCursor: {
            enabled: bool(cursor.enabled, d.magicCursor.enabled),
            shake: bool(cursor.shake, d.magicCursor.shake),
            circle: bool(cursor.circle, d.magicCursor.circle),
            waveShape: cursor.waveShape === 'selection' ? 'selection' : 'round',
            strength: cursor.strength === 'soft' ? 'soft' : 'strong',
            sensitivity,
            shapeSensitivity: SENSITIVITIES.includes(cursor.shapeSensitivity) ? cursor.shapeSensitivity : sensitivity,
            pauseInFullscreen: bool(cursor.pauseInFullscreen, d.magicCursor.pauseInFullscreen),
        },
    };
}

/** `raw` (the stored `agent` value) with `patch` applied. Keeps unknown and malformed keys. */
export function withAgent(raw, patch) {
    const next = { ...object(raw), ...patch };
    if (patch.magicCursor) next.magicCursor = { ...object(object(raw).magicCursor), ...patch.magicCursor };
    return next;
}
