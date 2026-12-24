// How long a shell component keeps running after it was last used, in each
// memory mode. `shell.lowMemory` in config.json turns low memory mode on
// (CONFIG.md, "Low memory mode"). No gi imports, so node tests can load it.
//
// null means the component never exits on its own. The one place to change
// these timeouts.

export const IDLE_EXIT_MS = Object.freeze({
    // The app grid: a later open after the exit takes about 0.6 s.
    grid: Object.freeze({ normal: 5 * 60_000, low: 60_000 }),
    // The launcher stays running by default so Super+Space is instant.
    launcher: Object.freeze({ normal: null, low: 60_000 }),
});

/** Whether a `shell` config object turns low memory mode on. Anything but `true` is off. */
export function lowMemoryMode(shell) {
    return !!shell && typeof shell === 'object' && !Array.isArray(shell) && shell.lowMemory === true;
}

/** Milliseconds `component` waits after its last use before it exits, or null for never. */
export function idleExitMs(component, lowMemory) {
    const t = IDLE_EXIT_MS[component];
    if (!t) throw new Error(`no idle exit timeout for ${component}`);
    return lowMemory ? t.low : t.normal;
}
