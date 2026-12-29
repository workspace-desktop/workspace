// Sleep, restart and shut down, for every place that offers them: the menus of
// the bar, the launcher, and the overview through run-action.js. All of them say
// the same about an app that holds one of these off, ask the same question, and
// tell the user when the computer did not do it.
//
// Pure: every call goes through `backend` (bus-call.js has the real one):
//   call(bus, name, path, iface, method, args)   see actions.js
//   gone(error)   whether the other side ended before it answered
//   uid           the number of the user
//
// logind knows who holds what (org.freedesktop.login1.Manager):
//   ListInhibitors   the locks of the apps. Only the modes "block" and "block-weak"
//                    refuse something, "delay" just gets a few seconds.
//   Can*             "yes" when the call works right now, also when a lock is there
//                    that does not count for this user. "na" and "no" when it never
//                    works. "challenge" needs a password, for example because
//                    somebody else is logged in. systemd 257 added "inhibited",
//                    "inhibitor-blocked" and "challenge-inhibitor-blocked".
// Since 257 the plain call is refused while an app blocks it, whatever its
// `interactive` argument says. Only the flag below goes on, and polkit then asks for the
// administrator password. Older versions do not know the flag and ask that
// question for the plain call.

const LOGIND = ['org.freedesktop.login1', '/org/freedesktop/login1', 'org.freedesktop.login1.Manager'];
const CORE = ['org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1'];
const NOTIFY = ['org.freedesktop.Notifications', '/org/freedesktop/Notifications', 'org.freedesktop.Notifications'];
const SKIP_INHIBITORS = 0x10; // SD_LOGIND_SKIP_INHIBITORS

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
 * { id: { can, apps: [{ name, why }], people: [name] } }. `rows` is ListInhibitors,
 * `sessions` is ListSessions, `uid` the user who asks.
 */
export function readAnswers({ rows, can, sessions, uid }) {
    const state = {};
    for (const [id, answer] of Object.entries(can)) {
        const apps = new Map();
        const free = answer === 'yes' || answer === 'na';
        for (const [what, who, why, mode] of free ? [] : rows ?? []) {
            if (!['block', 'block-weak'].includes(mode) || !`${what}`.split(':').includes(ACTIONS[id].lock)) continue;
            const name = cleanText(who) || 'An app';
            if (!apps.has(name)) apps.set(name, { name, why: cleanText(why).replace(/\.$/, '') });
        }
        const people = new Set();
        // Accounts below 1000 and from 60000 on are not people: the login screen has one.
        for (const [, user, name] of `${answer}`.startsWith('challenge') ? sessions ?? [] : [])
            if (user !== uid && user >= 1000 && user < 60000) people.add(cleanText(name) || 'Somebody');
        state[id] = { can: answer, apps: [...apps.values()], people: [...people] };
    }
    return state;
}

/** Ask logind about `ids`. After it refused the call because of an app, a "yes" does not count. */
export async function readPower(backend, ids = POWER_IDS, refused = false) {
    const ask = (method) => backend.call('system', ...LOGIND, method, null).then(([value]) => value, () => undefined);
    const [rows, ...answers] = await Promise.all([ask('ListInhibitors'), ...ids.map((id) => ask(`Can${ACTIONS[id].method}`))]);
    const can = Object.fromEntries(ids.map((id, i) => [id, refused && answers[i] === 'yes' ? 'inhibited' : answers[i]]));
    const sessions = answers.some((a) => `${a}`.startsWith('challenge')) ? await ask('ListSessions') : [];
    return readAnswers({ rows, can, sessions, uid: backend.uid });
}

/** Whether the computer can never do this for this user. */
export const isOff = (one) => one?.can === 'na' || one?.can === 'no';
const isBlocked = (one) => one.apps.length > 0 || /inhibit/.test(`${one.can}`);

const blocks = ({ name, why }, nouns) => `${name} blocks ${list(nouns)}${why ? `: "${why}"` : ''}`;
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
    const shared = Object.keys(state).filter((id) => state[id].people.length);
    if (shared.length) {
        const text = `${loggedIn(state[shared[0]].people)}, so ${list(nouns(shared))} ${shared.length === 1 ? 'needs' : 'need'} a password`;
        lines.push({ ids: shared, text });
    }
    for (const [id, one] of Object.entries(state))
        if (isOff(one) && !one.apps.length) lines.push({ ids: [id], text: offText(one, id) });
    return lines;
}

function reasons(one, id) {
    const noun = [ACTIONS[id].noun];
    const lines = one.apps.slice(0, NAMED).map((app) => blocks(app, noun));
    if (one.apps.length > NAMED) lines.push(more(one.apps.length - NAMED, noun));
    if (!lines.length && isBlocked(one)) lines.push(`An app blocks ${noun}`);
    if (one.people.length) lines.push(loggedIn(one.people));
    return lines.map((line) => `${line}.`).join('\n');
}

/** What to ask before `id`, or '' to sleep without a question. */
function questionText(one, id) {
    const against = reasons(one, id);
    return against ? `${against}\n\n${ACTIONS[id].anyway}` : ACTIONS[id].ask;
}

/** Tell the user that the computer did not do `id`, and why. */
async function tell(backend, id, why) {
    // A notification may read < and > as markup.
    const body = why.replaceAll('<', '‹').replaceAll('>', '›');
    await backend.call('session', ...NOTIFY, 'Notify', {
        sig: '(susssasa{sv}i)',
        values: ['Workspace', 0, 'dialog-warning-symbolic', ACTIONS[id].failed, body, [], {}, -1],
    }).catch(() => { /* nothing shows notifications */ });
    return { ok: false };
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

const tellOff = (backend, id, one) => tell(backend, id, reasons(one, id) || `${offText(one, id)}.`);

/**
 * For the Core, which shows its prompt itself: { body, blocked } to ask before
 * `id`, or null for a sleep that needs no question. {} when the computer cannot do
 * it, and the user was told.
 */
export async function powerQuestion(backend, id) {
    const one = (await readPower(backend, [id]))[id];
    if (isOff(one)) {
        await tellOff(backend, id, one);
        return {};
    }
    const body = questionText(one, id);
    return body ? { body, blocked: isBlocked(one) } : null;
}

/**
 * Do `id`. Asks on the system prompt first, with `title` above the question, but
 * sleeps without one when nothing speaks against it. `confirmed` means that the user
 * said yes already, and `skip` that they knew about the app that blocks it.
 * Resolves to { ok, cancelled }.
 */
export async function runPower(backend, id, { title = '', confirmed = false, skip = false } = {}) {
    for (let refused = false; ; refused = true) {
        const one = (await readPower(backend, [id], refused))[id];
        if (isOff(one)) return tellOff(backend, id, one);
        const question = confirmed ? '' : questionText(one, id);
        if (question) {
            try {
                const [choice] = await backend.call('session', ...CORE, 'Confirm', { sig: '(ss)', values: [title, question] });
                if (choice !== 'confirm') return { ok: false, cancelled: true };
            } catch (e) {
                return backend.gone?.(e) ? { ok: false } : tell(backend, id, 'Workspace could not ask you first.');
            }
            skip = isBlocked(one);
        }
        try {
            await callLogind(backend, id, skip);
            return { ok: true };
        } catch (e) {
            // The computer can be on its way down before the answer arrives.
            if (backend.gone?.(e)) return { ok: true };
            const message = `${e?.message ?? e}`;
            const blocked = message.includes('BlockedByInhibitorLock');
            // An app began to block it after the question, so ask again with its name.
            if (blocked && !confirmed && !skip) continue;
            const now = blocked || skip ? (await readPower(backend, [id], true))[id] : one;
            const why = [reasons(now, id)];
            if (/AccessDenied|InteractiveAuthorizationRequired|NotAuthorized/.test(message))
                why.push('Going on needs the administrator password.');
            else if (!blocked)
                why.push(`The system answered: "${cleanText(message.replace(/^GDBus\.Error:[\w.]+:/, ''))}"`);
            return tell(backend, id, why.filter(Boolean).join('\n'));
        }
    }
}
