// Features that are not finished. Their pages and entry points stay hidden until
// somebody turns them on in Settings > Labs, or uses them already.
// `doc` is config.json. Pure, no gi imports: the searches, the desktop menu, the
// first setup and the tour read it too. the-core/src/search/mod.rs (Labs) has the same rules.

const on = (value) => value?.enabled === true;
const plain = (value) => (value && typeof value === 'object' && !Array.isArray(value) ? value : {});

/** Does Voice remember? Off for everybody who finds Voice in Labs, on for those who had it before. */
export const remembers = (doc) => doc?.voiceMemory?.enabled === true
    || (typeof doc?.voiceMemory?.enabled !== 'boolean' && !(doc?.labs && typeof doc.labs === 'object' && !Array.isArray(doc.labs)));

/** `placed`: is a widget on the desktop? */
const USED = {
    voice: (doc) => on(doc.voice),
    voiceMemory: (doc) => labOn(doc, 'voice') && on(doc.voice) && remembers(doc),
    widgets: (doc, placed) => placed,
    agentWorkspaces: (doc) => on(doc.agentWorkspaces),
    tour: () => false,
};

export const LAB_IDS = Object.keys(USED);

/** Is the feature there? Something in use never disappears. */
export function labOn(doc, id, placed = false) {
    if (!doc || typeof doc !== 'object') return false;
    if (id === 'voiceMemory' && !labOn(doc, 'voice')) return false;
    return doc.labs?.[id] === true || USED[id](doc, placed);
}

/** Change `doc`. Off also turns the feature itself off, and keeps its settings. */
export function setLab(doc, id, value) {
    // The first change to Labs must not turn off a memory that was on.
    if (!doc.labs && on(doc.voice) && remembers(doc)) doc.voiceMemory = { ...plain(doc.voiceMemory), enabled: true };
    doc.labs = { ...plain(doc.labs), [id]: value };
    const feature = (key, enabled) => { doc[key] = { ...plain(doc[key]), enabled }; };
    if (id === 'voiceMemory' || id === 'agentWorkspaces') feature(id, value);
    // Voice needs a model first, so its page turns it on.
    else if (id === 'voice' && !value && doc.voice) feature('voice', false);
}
