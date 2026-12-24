// Which search providers are on: config.json's `search` section.
//
//   "search": { "calculator": true, "settings": true, "actions": true, "currency": false }
//
// Apps are always searched. Currency conversion is off until the user turns
// it on, because it downloads exchange rates. workspace-core reads the same keys
// (desktop/workspace-core/src/search/mod.rs). Pure (no gi imports).

const PROVIDER_DEFAULTS = Object.freeze({
    calculator: true,
    settings: true,
    actions: true,
    currency: false,
});

/** The provider switches in a parsed config.json (anything else gives the defaults). */
export function searchConfig(doc) {
    const s = doc && typeof doc === 'object' && !Array.isArray(doc) ? doc.search : null;
    const out = { ...PROVIDER_DEFAULTS };
    if (!s || typeof s !== 'object' || Array.isArray(s)) return out;
    for (const k of Object.keys(PROVIDER_DEFAULTS)) {
        if (typeof s[k] === 'boolean') out[k] = s[k];
    }
    return out;
}
