// Sleep, restart and shut down, for every place that offers them: the menus of
// the bar, the launcher, and the overview through run-action.js. All of them say
// the same about an app that holds one of these off, ask the same question, and
// tell the user when the computer did not do it.
//
// Pure: every call goes through `backend` (bus-call.js has the real one):
//   call(bus, name, path, iface, method, args)   see actions.js
//   variant(signature, value)   a value for a D-Bus field that takes any type
//   gone(error)   whether the other side ended before it answered
//   uid           the number of the user
//
// logind knows who holds what (org.freedesktop.login1.Manager):
//   ListInhibitors   the locks of the apps. "block" refuses for everyone, "block-weak"
//                    for everyone but its own user. "delay" just gets a few seconds.
//   Can*             "na" and "no" when it never works, "challenge" when it needs a
//                    password, for example because somebody else is logged in. "yes" can
//                    come with a lock that refuses the call all the same. systemd 260
//                    added "inhibited", "inhibitor-blocked" and
//                    "challenge-inhibitor-blocked".
// Since systemd 257 the plain call is refused while an app blocks it, whatever its
// `interactive` argument says. The answer is AccessDenied, and 262 has its own error for it.
// Only the flag below goes on, and polkit then asks for the administrator password. Older
// versions do not know the flag and ask that question for the plain call.

const LOGIND = ['org.freedesktop.login1', '/org/freedesktop/login1', 'org.freedesktop.login1.Manager'];
const CORE = ['org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1'];
const NOTIFY = ['org.freedesktop.Notifications', '/org/freedesktop/Notifications', 'org.freedesktop.Notifications'];
const SKIP_INHIBITORS = 0x10; // SD_LOGIND_SKIP_INHIBITORS
/** How logind says that a lock refused the call: the error of 262, the text before that. */
const REFUSED_BY_LOCK = /BlockedByInhibitorLock|block inhibitor/;
const URGENT = 2;

// `ask` is the question when nothing speaks against it. Sleep has none.
const ACTIONS = {
    suspend: {
        method: 'Suspend', lock: 'sleep', noun: 'sleep', verb: 'sleep', ask: '',
        anyway: 'Sleep anyway?', failed: 'The computer did not go to sleep',
    },
    restart: {
        method: 'Reboot', lock: 'shutdown', noun: 'restart', verb: 'restart', ask: 'Restart the computer.',
        anyway: 'Restart the computer anyway?', failed: 'The computer did not restart',
    },
    'power-off': {
        method: 'PowerOff', lock: 'shutdown', noun: 'shutdown', verb: 'shut down', ask: 'Shut down the computer.',
        anyway: 'Shut down the computer anyway?', failed: 'The computer did not shut down',
    },
};
/** The ids of these actions in data/actions.json. */
export const POWER_IDS = Object.keys(ACTIONS);

const NAMED = 2; // apps and people named before the rest is a number
const MAX_TEXT = 80;

/** One short line of a text that an app wrote. */
export function cleanText(raw) {
    const text = `${raw ?? ''}`.slice(0, 1000)
        .replace(/[\p{Cc}\p{Zl}\p{Zp}\s]+/gu, ' ')
        .replace(/[\p{Cf}\p{Cs}]/gu, '')
        .replaceAll('"', "'")
        .trim();
    return [...text].slice(0, MAX_TEXT).join('').trim();
}

const list = (words) => (words.length < 2 ? words.join('') : `${words.slice(0, -1).join(', ')} and ${words.at(-1)}`);

/**
 * What logind's answers mean for each action in `can` ({ id: answer of Can* }):
 * { id: { can, blocked, apps: [{ name, why }], people: [name] } }. `rows` is
 * ListInhibitors, `sessions` is ListSessions, `uid` the user who asks. `refused` when
 * logind refused the call because of a lock, which counts more than its other answers.
 */
export function readAnswers({ rows, can, sessions, uid, refused = false }) {
    const state = {};
    for (const [id, answer] of Object.entries(can)) {
        const apps = new Map();
        for (const [what, who, why, mode, owner] of answer === 'na' ? [] : rows ?? []) {
            if (mode !== 'block' && (mode !== 'block-weak' || owner === uid)) continue;
            if (!`${what}`.split(':').includes(ACTIONS[id].lock)) continue;
            const name = cleanText(who);
            if (!apps.has(name)) apps.set(name, { name, why: cleanText(why).replace(/\.$/, '') });
        }
        const people = new Set();
        // Accounts below 1000 and from 60000 on are not people: the login screen has one.
        for (const [, user, name] of `${answer}`.startsWith('challenge') ? sessions ?? [] : [])
            if (user !== uid && user >= 1000 && user < 60000) people.add(cleanText(name) || 'Somebody');
        const blocked = refused || apps.size > 0 || /inhibit/.test(`${answer}`);
        state[id] = { can: answer, blocked, apps: [...apps.values()], people: [...people] };
    }
    return state;
}

/** Ask logind about `ids`. */
export async function readPower(backend, ids = POWER_IDS, refused = false) {
    const ask = (method) => backend.call('system', ...LOGIND, method, null).then(([value]) => value, () => undefined);
    const [rows, ...answers] = await Promise.all([ask('ListInhibitors'), ...ids.map((id) => ask(`Can${ACTIONS[id].method}`))]);
    const can = Object.fromEntries(ids.map((id, i) => [id, answers[i]]));
    const sessions = answers.some((a) => `${a}`.startsWith('challenge')) ? await ask('ListSessions') : [];
    return readAnswers({ rows, can, sessions, uid: backend.uid, refused });
}

/** Whether the computer can never do this for this user. */
export const isOff = (one) => one?.can === 'na' || one?.can === 'no';

// The quotes tell the words of an app from ours: one can call itself "Nothing".
const blocks = ({ name, why }, nouns) => `${name ? `"${name}"` : 'An app'} blocks ${list(nouns)}${why ? `: "${why}"` : ''}`;
const more = (count, nouns) => `${count} more ${count === 1 ? 'app blocks' : 'apps block'} ${list(nouns)}`;
const loggedIn = (people) => {
    const names = people.slice(0, NAMED);
    if (people.length > NAMED) names.push(`${people.length - NAMED} more`);
    return `${list(names)} ${people.length === 1 ? 'is' : 'are'} also logged in`;
};
const offText = (one, id) => (one.can === 'na'
    ? `This computer cannot ${ACTIONS[id].verb}`
    : `You are not allowed to ${id === 'suspend' ? 'put this computer to sleep' : `${ACTIONS[id].verb} this computer`}`);

/**
 * The lines for a menu that offers the actions in `state`: [{ ids, text }], each
 * with the actions it is about. An app that blocks several gets one line.
 */
export function powerNotes(state) {
    const nouns = (ids) => ids.map((id) => ACTIONS[id].noun);
    const apps = new Map();
    const lines = [];
    for (const [id, one] of Object.entries(state)) {
        for (const app of one.apps) {
            if (!apps.has(app.name)) apps.set(app.name, { ...app, ids: [] });
            apps.get(app.name).ids.push(id);
        }
    }
    const all = [...apps.values()];
    for (const app of all.slice(0, NAMED)) lines.push({ ids: app.ids, text: blocks(app, nouns(app.ids)) });
    const rest = all.slice(NAMED);
    if (rest.length) {
        const ids = Object.keys(state).filter((id) => rest.some((app) => app.ids.includes(id)));
        lines.push({ ids, text: more(rest.length, nouns(ids)) });
    }
    const unnamed = Object.keys(state).filter((id) => state[id].blocked && !state[id].apps.length);
    if (unnamed.length) lines.push({ ids: unnamed, text: blocks({}, nouns(unnamed)) });
    const shared = Object.keys(state).filter((id) => state[id].people.length);
    if (shared.length) {
        const text = `${loggedIn(state[shared[0]].people)}, so ${list(nouns(shared))} ${shared.length === 1 ? 'needs' : 'need'} a password`;
        lines.push({ ids: shared, text });
    }
    for (const [id, one] of Object.entries(state))
        if (isOff(one) && !one.blocked) lines.push({ ids: [id], text: offText(one, id) });
    return lines;
}

function reasons(one, id) {
    const noun = [ACTIONS[id].noun];
    const lines = one.apps.slice(0, NAMED).map((app) => blocks(app, noun));
    if (one.apps.length > NAMED) lines.push(more(one.apps.length - NAMED, noun));
    if (!lines.length && one.blocked) lines.push(blocks({}, noun));
    if (one.people.length) lines.push(loggedIn(one.people));
    return lines.map((line) => `${line}.`).join('\n');
}

/** What to ask before `id`, or '' to sleep without a question. */
function questionText(one, id) {
    const against = reasons(one, id);
    return against ? `${against}\n\n${ACTIONS[id].anyway}` : ACTIONS[id].ask;
}

/** Tell the user that the computer did not do `id`, and why. */
async function tell(backend, id, why, title = ACTIONS[id].failed) {
    // A notification may read < and > as markup.
    const body = (why || 'The system did not say why.').replaceAll('<', '‹').replaceAll('>', '›');
    try {
        await backend.call('session', ...NOTIFY, 'Notify', {
            sig: '(susssasa{sv}i)',
            // Urgent: it answers a click, so Do Not Disturb must not hold it back.
            values: ['Workspace', 0, 'dialog-warning-symbolic', title, body, [], { urgency: backend.variant('y', URGENT) }, -1],
        });
    } catch {
        return { ok: false }; // nothing shows notifications
    }
    return { ok: false, told: true };
}

async function callLogind(backend, id, skip) {
    const { method } = ACTIONS[id];
    if (skip) {
        try {
            return await backend.call('system', ...LOGIND, `${method}WithFlags`, { sig: '(t)', values: [SKIP_INHIBITORS] });
        } catch (e) {
            if (!/DBus\.Error\.(InvalidArgs|UnknownMethod)\b/.test(`${e?.message}`)) throw e;
        }
    }
    return backend.call('system', ...LOGIND, method, { sig: '(b)', values: [true] });
}

/**
 * Whether a yes to the question about `asked` is also one to `one`. When the names are
 * missing the second time, another app can be the one that blocks it now.
 */
const covers = (asked, one) => !one.blocked || (asked.blocked
    && (one.apps.length > 0 || asked.apps.length === 0)
    && one.apps.every(({ name }) => asked.apps.some((app) => app.name === name)));

/**
 * Do `id`, after a yes to `confirm(question)`. The question is empty for a sleep that
 * nothing speaks against. Without `confirm` that sleep starts at once, and every
 * other question goes to the system prompt with `title` above it. A yes counts for the
 * apps that the question was about. Another one that blocks it by then gets its own
 * question, once. Resolves to { ok, cancelled, told }.
 */
export async function runPower(backend, id, { title = '', confirm } = {}) {
    const onPrompt = async (question) => question === ''
        || (await backend.call('session', ...CORE, 'Confirm', { sig: '(ss)', values: [title, question] }))[0] === 'confirm';
    let asked = null;
    let refused = false;
    for (let questions = 0; ;) {
        const one = (await readPower(backend, [id], refused))[id];
        if (isOff(one)) return tell(backend, id, reasons(one, id) || `${offText(one, id)}.`);
        if (!asked || !covers(asked, one)) {
            const question = questionText(one, id);
            if (question && questions++ === 2) return tell(backend, id, reasons(one, id));
            try {
                if (!await (confirm ?? onPrompt)(question)) return { ok: false, cancelled: true };
            } catch (e) {
                return backend.gone(e) ? { ok: false } : tell(backend, id, 'Workspace could not ask you first.');
            }
            asked = one;
            if (question) {
                refused = false; // that took a while, so look again
                continue;
            }
        }
        try {
            // Only what it says now counts: a plain call finds a lock that nobody told us of.
            await callLogind(backend, id, one.blocked);
            return { ok: true };
        } catch (e) {
            // The computer can be on its way down before the answer arrives.
            if (backend.gone(e)) return { ok: true };
            const message = `${e?.message ?? e}`;
            const blocked = REFUSED_BY_LOCK.test(message);
            if (blocked && !one.blocked) {
                refused = true;
                continue;
            }
            if (message.includes('OperationInProgress'))
                return tell(backend, id, 'The computer is already going to sleep or shutting down.', 'Already under way');
            const why = [reasons((await readPower(backend, [id], blocked))[id], id)];
            const answer = cleanText(message.replace(/^GDBus\.Error:[\w.]+:/, ''));
            if (!blocked && /AccessDenied|InteractiveAuthorizationRequired|NotAuthorized/.test(message))
                why.push('Going on needs the administrator password.');
            else if (!blocked && answer)
                why.push(`The system answered: "${answer}"`);
            return tell(backend, id, why.filter(Boolean).join('\n'));
        }
    }
}
