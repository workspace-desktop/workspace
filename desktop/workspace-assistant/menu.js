// The "To" menu of the Magic Cursor sheet: which tab each destination is on
// and the words next to it. No gi imports: node runs the tests.

/** Assistants with a tab of their own. The rest go under More. */
const OWN_TAB = ['claude-code', 'codex'];
/** How many threads the T3 Code tab lists before "All threads and projects". */
export const RECENT = 5;

/**
 * The tabs of the menu, in order. Each has an id, a title and its destinations.
 * Only destinations that can receive a message are passed in, so an empty tab
 * is left out. T3 Code keeps its tab while its threads load.
 */
export function tabs({ local = false, threads = [], agents = [], bots = [] }) {
    const out = [];
    if (!local) out.push({ id: 't3', title: 'T3 Code', targets: threads.slice(0, RECENT) });
    for (const id of OWN_TAB) {
        const agent = agents.find(a => a.id === id);
        if (agent) out.push({ id, title: agent.title, targets: [agent] });
    }
    const rest = [...(local ? [] : bots), ...agents.filter(a => !OWN_TAB.includes(a.id))];
    if (rest.length) out.push({ id: 'more', title: local ? 'On this computer' : 'More', targets: rest });
    return out;
}

/** The tab that holds a destination. */
export function tabOf(target) {
    if (!target) return 't3';
    if (target.kind === 'thread' || target.kind === 'project') return 't3';
    if (target.kind === 'agent' && OWN_TAB.includes(target.id)) return target.id;
    return 'more';
}

/** What the send button says for a destination. */
export function sendLabel(target) {
    if (target?.waiting) return 'Answer';
    if (target?.busy) return 'Queue';
    return 'Send';
}

/** The quiet note on a thread row: its state when it has one, else where and when. */
export function threadNote(thread, project, updated) {
    if (thread.waiting) return 'asks you';
    if (thread.busy) return 'working';
    return [project, updated].filter(Boolean).join(', ');
}
