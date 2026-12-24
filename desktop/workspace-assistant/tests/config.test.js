// node desktop/workspace-assistant/tests/config.test.js
import assert from 'node:assert/strict';
import { AGENT_DEFAULTS, agentConfig, withAgent } from '../config.js';

const defaults = JSON.parse(JSON.stringify(AGENT_DEFAULTS));
for (const doc of [undefined, null, 'x', {}, { agent: null }, { agent: [] }, { agent: { magicCursor: 3 } },
    { agent: { default: '../x', localModel: 'a b', localOnly: 'yes', magicCursor: { enabled: 1, sensitivity: 'wild' } } }])
    assert.deepEqual(agentConfig(doc), defaults, JSON.stringify(doc));
assert.equal(agentConfig({ agent: { default: 'claude-code' } }).default, 'claude-code');
const cfg = agentConfig({ agent: { magicCursor: { enabled: true, shake: false, sensitivity: 'firm' } } });
assert.deepEqual(cfg.magicCursor, { enabled: true, shake: false, circle: true, sensitivity: 'firm', shapeSensitivity: 'firm', strength: 'strong', waveShape: 'round', pauseInFullscreen: true });
assert.equal(agentConfig({ agent: { magicCursor: { circle: false } } }).magicCursor.circle, false);
// Shapes follow the shake setting until they have their own.
assert.equal(agentConfig({ agent: { magicCursor: { sensitivity: 'gentle', shapeSensitivity: 'high' } } }).magicCursor.shapeSensitivity, 'high');
assert.equal(agentConfig({ agent: { magicCursor: { sensitivity: 'gentle', shapeSensitivity: 'loud' } } }).magicCursor.shapeSensitivity, 'gentle');
assert.equal(agentConfig({ agent: { magicCursor: { circle: 'no' } } }).magicCursor.circle, true);
assert.deepEqual(withAgent({ keep: 1, magicCursor: { shake: false } }, { magicCursor: { enabled: true } }),
    { keep: 1, magicCursor: { shake: false, enabled: true } });
assert.deepEqual(withAgent([], { default: null }), { default: null });
console.log('all passed');
const custom = agentConfig({ agent: { magicCursor: { strength: 'soft', waveShape: 'selection' } } });
assert.equal(custom.magicCursor.strength, 'soft');
assert.equal(custom.magicCursor.waveShape, 'selection');
