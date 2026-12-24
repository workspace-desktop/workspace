// Pure startup, remote-invocation, and idle-exit decisions for workspace-grid.
// Kept free of GTK imports so tests can drive every state transition directly.
// The idle timeouts themselves live in workspace-theme/idle-exit.js.

import { idleExitMs } from '../workspace-theme/idle-exit.js';

/**
 * Decide how workspace-grid handles an activation or command-line invocation.
 *
 * Returns one of:
 * - 'show'        open and request Overview1 stage 2
 * - 'show-follow' open for an active stage 2 without echoing SetState(2)
 * - 'toggle'      flip visibility for a bare re-invocation or dock click
 * - 'idle-cancel' stage 2 ended before --show arrived; stay hidden and arm idle exit
 * - 'prewarm'     an open is likely soon: get ready without showing
 * - 'noop'        already visible on --show or --prewarm
 */
export function resolveInvocation({
    showFlag = false,
    prewarmFlag = false,
    firstRun = false,
    visible = false,
    overviewState = null,
}) {
    if (showFlag) {
        if (visible) return 'noop';
        if (overviewState === 2 || overviewState === null) return 'show-follow';
        return 'idle-cancel';
    }
    if (prewarmFlag) {
        if (visible) return 'noop';
        // Stage 2 began before this grid was up and nothing draws it yet.
        if (overviewState === 2) return 'show-follow';
        return 'prewarm';
    }
    return firstRun ? 'show' : 'toggle';
}

/**
 * Whether the idle exit timer may quit the process right now. Never while the
 * grid is on screen or fading out, while it paints its pre-warm frame, while a
 * workspace-switch launch waits, or while the overview is open (an app grid
 * open is likely then).
 */
export function canIdleExit({
    visible = false, unmapPending = false, pendingLaunches = 0, overviewOpen = false,
} = {}) {
    return !visible && !unmapPending && pendingLaunches <= 0 && !overviewOpen;
}

/**
 * Milliseconds the grid stays after it was last closed, or null for never.
 * `keepLoaded` (config.json `shell.keepGridLoaded`) keeps it running. A grid
 * that was never shown (a pre-warm nobody used, or a --show that came too late)
 * has the short timeout, as in low memory mode.
 */
export function gridIdleExitMs({ keepLoaded = false, lowMemory = false, shown = false } = {}) {
    if (keepLoaded) return null;
    return idleExitMs('grid', lowMemory || !shown);
}

/** Whether a `shell` config object asks to keep the app grid loaded. Only `true` does. */
export function keepGridLoaded(shell) {
    return !!shell && typeof shell === 'object' && !Array.isArray(shell) && shell.keepGridLoaded === true;
}
