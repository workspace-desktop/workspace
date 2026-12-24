// Headless checks for the idle exit timeouts (idle-exit.js, no gi imports).
// Run: node desktop/workspace-theme/tests/idle-exit.test.js
import assert from 'node:assert/strict';

import { IDLE_EXIT_MS, idleExitMs, lowMemoryMode } from '../idle-exit.js';

{
    // Default mode: the grid exits after 5 minutes, the launcher never.
    assert.equal(idleExitMs('grid', false), 300_000);
    assert.equal(idleExitMs('launcher', false), null);
}
{
    // Low memory mode: both exit after 60 seconds.
    assert.equal(idleExitMs('grid', true), 60_000);
    assert.equal(idleExitMs('launcher', true), 60_000);
}
{
    // Low memory mode never waits longer than the default.
    for (const [name, t] of Object.entries(IDLE_EXIT_MS)) {
        assert.ok(t.low !== null, `${name} exits in low memory mode`);
        assert.ok(t.normal === null || t.low <= t.normal, `${name} exits sooner in low memory mode`);
    }
}
{
    // Only `lowMemory: true` turns it on; a missing, broken or truthy value is off.
    assert.equal(lowMemoryMode({ lowMemory: true }), true);
    for (const shell of [undefined, null, {}, [], 'x', 7, { lowMemory: false },
        { lowMemory: 'true' }, { lowMemory: 1 }, [true]]) {
        assert.equal(lowMemoryMode(shell), false, JSON.stringify(shell));
    }
}
{
    assert.throws(() => idleExitMs('wallpaper', false), /no idle exit timeout/);
}
console.log('idle-exit: ok');
