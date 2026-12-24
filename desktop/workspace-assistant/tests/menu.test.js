import assert from 'node:assert/strict';
import { tabs, tabOf, sendLabel, threadNote, RECENT } from '../menu.js';

const agent = (id, title = id) => ({ kind: 'agent', id, title, agent: { id } });
const thread = (id, extra = {}) => ({ kind: 'thread', id, title: 'Thread ' + id, ...extra });
const threads = Array.from({ length: 8 }, (_, i) => thread(String(i)));
const agents = [agent('claude-code', 'Claude Code'), agent('codex', 'Codex'), agent('opencode', 'OpenCode'), agent('web-claude', 'Claude')];
const bots = [{ kind: 'bot', id: 'hal', title: 'Hal' }];

// T3 Code first with its newest threads, then the two assistants, then the rest.
let list = tabs({ threads, agents, bots });
assert.deepEqual(list.map(t => t.id), ['t3', 'claude-code', 'codex', 'more']);
assert.equal(list[0].targets.length, RECENT);
assert.deepEqual(list[0].targets.map(t => t.id), ['0', '1', '2', '3', '4']);
assert.deepEqual(list[3].targets.map(t => t.id), ['hal', 'opencode', 'web-claude']);
assert.equal(list[3].title, 'More');

// An assistant that is not installed has no tab. T3 Code keeps its tab while threads load.
list = tabs({ threads: [], agents: [agent('opencode')], bots: [] });
assert.deepEqual(list.map(t => t.id), ['t3', 'more']);
assert.deepEqual(tabs({ agents: [] }).map(t => t.id), ['t3']);

// Local-only mode: no T3 Code, no bots, only what stays on this computer.
list = tabs({ local: true, threads, agents: [agent('local', 'Local model')], bots });
assert.deepEqual(list.map(t => t.id), ['more']);
assert.equal(list[0].title, 'On this computer');
assert.deepEqual(list[0].targets.map(t => t.id), ['local']);

assert.equal(tabOf(thread('1')), 't3');
assert.equal(tabOf({ kind: 'project', path: '/p' }), 't3');
assert.equal(tabOf(agent('codex')), 'codex');
assert.equal(tabOf(agent('web-grok')), 'more');
assert.equal(tabOf(bots[0]), 'more');
assert.equal(tabOf(null), 't3');

// A thread that is working queues the message, one that asks gets an answer.
assert.equal(sendLabel(thread('1')), 'Send');
assert.equal(sendLabel(thread('1', { busy: true })), 'Queue');
assert.equal(sendLabel(thread('1', { waiting: true })), 'Answer');
assert.equal(sendLabel(thread('1', { waiting: true, busy: true })), 'Answer');
assert.equal(sendLabel(agent('codex')), 'Send');
assert.equal(sendLabel(null), 'Send');

assert.equal(threadNote(thread('1', { busy: true }), 'Workspace', '2 min ago'), 'working');
assert.equal(threadNote(thread('1', { waiting: true }), 'Workspace', 'now'), 'asks you');
assert.equal(threadNote(thread('1'), 'Workspace', '2 min ago'), 'Workspace, 2 min ago');
assert.equal(threadNote(thread('1'), 'Workspace', ''), 'Workspace');
console.log('Magic Cursor menu tests passed.');
