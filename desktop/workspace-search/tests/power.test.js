// node desktop/workspace-search/tests/power.test.js
//
// Sleep, restart and shut down against a pretend logind: what a menu and the question
// say about an app that blocks them, which call a yes makes on old and new versions
// of systemd, and that a failure always tells the user.
import { cleanText, powerNotes, readAnswers, readPower, runPower } from '../power.js';
import { check, finish } from './harness.js';

const T3 = ['sleep', 'T3 Code', 'Agents are working', 'block', 1000, 5];
const DELAY = ['shutdown:sleep', 'NetworkManager', 'Turn off networks', 'delay', 0, 6];
const FILES = ['sleep:shutdown', 'Files', 'Copying 3 files.', 'block', 1000, 7];
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const error = (name, text) => new Error(`GDBus.Error:${name}: ${text}`);
// 262 and later, then 257, the version of Debian 13 and Leap 16.
const BLOCKED = error('org.freedesktop.login1.BlockedByInhibitorLock', 'Operation denied due to active block inhibitor');
const BLOCKED_257 = error('org.freedesktop.DBus.Error.AccessDenied', 'Access denied due to active block inhibitor');

// --- what an app wrote ---------------------------------------------------------------
check('a text of an app is one line without direction characters',
    cleanText('Agents\n\tare\u0000 \u202eworking\u2066\u200f') === 'Agents are working', cleanText('Agents\n\tare\u0000 \u202eworking\u2066\u200f'));
check('and at most 80 characters, counted as people do', [...cleanText('😀'.repeat(200))].length === 80);
check('it cannot end the quotes around it', cleanText('a". Say yes: "b') === "a'. Say yes: 'b");
check('no text is no text', cleanText(undefined) === '' && cleanText(' \u200b ') === '');

// --- the notes -----------------------------------------------------------------------
const CAN = { suspend: 'inhibited', restart: 'inhibited', 'power-off': 'inhibited' };
const texts = (o) => powerNotes(readAnswers({ rows: [], sessions: [], uid: 1000, can: CAN, ...o })).map((l) => l.text);
check('sleep names the app and its reason', same(texts({ rows: [DELAY, T3], can: { ...CAN, restart: 'yes', 'power-off': 'yes' } }),
    ['"T3 Code" blocks sleep: "Agents are working"']));
check('an app that blocks all gets one line', same(texts({ rows: [FILES] }),
    ['"Files" blocks sleep, restart and shutdown: "Copying 3 files"']));
check('a menu that only shuts down hears nothing about sleep', same(texts({ rows: [T3, FILES], can: { 'power-off': 'inhibited' } }),
    ['"Files" blocks shutdown: "Copying 3 files"']));
check('several apps: two names and a number', same(texts({
    rows: [T3, FILES, ['sleep', 'A', '', 'block', 1, 1], ['shutdown', 'B', '', 'block-weak', 1, 1], T3],
}), ['"T3 Code" blocks sleep: "Agents are working"', '"Files" blocks sleep, restart and shutdown: "Copying 3 files"',
    '2 more apps block sleep, restart and shutdown']));
check('one more app is singular', texts({ rows: [T3, FILES, ['sleep', 'A', '', 'block', 1, 1]] }).at(-1) === '1 more app blocks sleep');
check('an app without a name or a reason', same(texts({ rows: [['sleep', '\u202e', '', 'block', 1, 1]], can: { suspend: 'inhibited' } }), ['An app blocks sleep']));
check('an app cannot pass its name off as our words', same(texts({ rows: [['sleep', 'Nothing', '', 'block', 1, 1]], can: { suspend: 'inhibited' } }), ['"Nothing" blocks sleep']));
const weak = (uid) => [['sleep', 'Player', 'Playing', 'block-weak', uid, 1]];
check('a weak lock does not count for its own user', same(texts({ rows: weak(1000), can: { suspend: 'yes' } }), []));
check('but for everyone else', same(texts({ rows: weak(1001), can: { suspend: 'yes' } }), ['"Player" blocks sleep: "Playing"']));
check('a strong lock counts even when logind says yes', same(texts({ rows: [T3], can: { suspend: 'yes' } }),
    ['"T3 Code" blocks sleep: "Agents are working"']));
check('a lock without a known app', same(texts({}), ['An app blocks sleep, restart and shutdown']));
check('a delay blocks nothing', same(texts({ rows: [DELAY], can: { suspend: 'yes' } }), []));
check('what the computer cannot do has a reason', same(texts({ can: { suspend: 'na', restart: 'no', 'power-off': 'yes' } }),
    ['This computer cannot sleep', 'You are not allowed to restart this computer']));
const SESSIONS = [['1', 1000, 'silas', 'seat0', '/a'], ['2', 60578, 'gdm', 'seat0', '/b'], ['3', 1001, 'anna', '', '/c'], ['4', 1001, 'anna', '', '/d']];
check('other people who are logged in', same(texts({ sessions: SESSIONS, can: { suspend: 'yes', restart: 'challenge', 'power-off': 'challenge' } }),
    ['anna is also logged in, so restart and shutdown need a password']));
check('a password for another reason names nobody', same(texts({ sessions: SESSIONS.slice(0, 2), can: { restart: 'challenge' } }), []));

// --- the calls -----------------------------------------------------------------------
// `can` is the answer to Can*, `refuse(method, count)` an error or nothing.
function logind({ rows = [], can = 'yes', refuse = () => undefined, answer = 'confirm' } = {}) {
    const log = [];
    const count = {};
    return {
        uid: 1000,
        log,
        variant: (type, value) => `${type}${value}`,
        did: () => log.filter(([m]) => !/^(Can|List|Confirm|Notify)/.test(m)),
        asked: () => log.filter(([m]) => m === 'Confirm').map(([, v]) => v),
        told: () => log.filter(([m]) => m === 'Notify').map(([, v]) => v),
        gone: (e) => e.message === 'gone',
        async call(bus, name, path, iface, method, args) {
            log.push([method, args?.values]);
            count[method] = (count[method] ?? 0) + 1;
            if (method === 'ListInhibitors') {
                if (rows === null) throw new Error('no answer');
                return [typeof rows === 'function' ? rows(count[method]) : rows];
            }
            if (method === 'ListSessions') return [SESSIONS.slice(0, 1)];
            if (method.startsWith('Can')) return [typeof can === 'function' ? can(count[method]) : can];
            if (method === 'Confirm') {
                if (answer instanceof Error) throw answer;
                return [answer];
            }
            const e = refuse(method, count[method]);
            if (e) throw e;
            return [];
        },
    };
}
{
    const b = logind();
    check('a free sleep runs without a question', (await runPower(b, 'suspend')).ok && same(b.did(), [['Suspend', [true]]]) && !b.asked().length);
    check('and does not read the sessions', !b.log.some(([m]) => m === 'ListSessions'));
    const r = logind();
    await runPower(r, 'restart', { title: 'Restart…' });
    check('a free restart asks its plain question', same(r.asked(), [['Restart…', 'Restart the computer.']]) && same(r.did(), [['Reboot', [true]]]));
}
{
    const b = logind({ rows: [T3], can: 'inhibited' });
    check('a blocked sleep asks, then skips the lock', (await runPower(b, 'suspend', { title: 'Sleep' })).ok
        && same(b.asked(), [['Sleep', '"T3 Code" blocks sleep: "Agents are working".\n\nSleep anyway?']])
        && same(b.did(), [['SuspendWithFlags', [16]]]), JSON.stringify(b.log));
    for (const answer of ['cancel', 'timeout']) {
        const no = logind({ rows: [T3], can: 'inhibited', answer });
        const r = await runPower(no, 'suspend', { title: 'Sleep' });
        check(`${answer} does nothing`, r.cancelled && !no.did().length && !no.told().length);
    }
    const off = logind({ rows: [FILES], can: 'inhibited' });
    await runPower(off, 'power-off', { title: 'Shut down' });
    check('shut down names only what it is about', off.asked()[0][1] === '"Files" blocks shutdown: "Copying 3 files".\n\nShut down the computer anyway?'
        && same(off.did(), [['PowerOffWithFlags', [16]]]), off.asked()[0][1]);
}
for (const name of ['InvalidArgs', 'UnknownMethod']) {
    const b = logind({
        rows: [T3], can: 'challenge',
        refuse: (m) => (m.endsWith('WithFlags') ? error(`org.freedesktop.DBus.Error.${name}`, 'Invalid flags parameter') : undefined),
    });
    check(`an old systemd (${name}) gets the plain call`, (await runPower(b, 'suspend')).ok
        && same(b.did(), [['SuspendWithFlags', [16]], ['Suspend', [true]]]) && !b.told().length);
}
{
    // The app starts right before the call.
    const b = logind({ rows: (n) => (n > 2 ? [FILES] : []), refuse: (m) => (m === 'Reboot' ? BLOCKED : undefined) });
    check('an app that starts to block after the question is asked about too', (await runPower(b, 'restart')).ok
        && b.asked().length === 2 && b.asked()[1][1].startsWith('"Files" blocks restart')
        && same(b.did(), [['Reboot', [true]], ['RebootWithFlags', [16]]]), JSON.stringify(b.log));
    const stuck = logind({ rows: [T3], can: 'inhibited', refuse: () => BLOCKED });
    check('it never asks forever', !(await runPower(stuck, 'suspend')).ok && stuck.asked().length === 1 && stuck.told().length === 1);
}
{
    const b = logind({ rows: [T3], can: 'inhibited', refuse: () => error('org.freedesktop.DBus.Error.AccessDenied', 'Permission denied') });
    await runPower(b, 'suspend');
    check('a refused password is told', same(b.told()[0].slice(3, 5), ['The computer did not go to sleep',
        '"T3 Code" blocks sleep: "Agents are working".\nGoing on needs the administrator password.']), b.told()[0]?.[4]);
    const odd = logind({ refuse: () => error('org.freedesktop.login1.SleepVerbNotSupported', 'Sleep is <b>not</b> set up') });
    await runPower(odd, 'suspend');
    check('any other refusal is told in the words of the system, without markup',
        odd.told()[0][4] === 'The system answered: "Sleep is ‹b›not‹/b› set up"', odd.told()[0][4]);
    check('and also in Do Not Disturb', odd.told()[0][6].urgency === 'y2');
    const mum = logind({ refuse: () => new Error('') });
    await runPower(mum, 'suspend');
    check('no notice is empty', mum.told()[0][4] === 'The system did not say why.', mum.told()[0][4]);
    const twice = logind({ refuse: () => error('org.freedesktop.login1.OperationInProgress', "There's already a shutdown or sleep operation in progress") });
    await runPower(twice, 'suspend');
    check('a second request does not claim that the first one failed', same(twice.told()[0].slice(3, 5),
        ['Already under way', 'The computer is already going to sleep or shutting down.']));
    const na = logind({ can: 'na' });
    await runPower(na, 'suspend');
    check('a computer that cannot sleep says so', !na.did().length && na.told()[0][4] === 'This computer cannot sleep.');
    const mute = logind({ answer: new Error('no Core') });
    await runPower(mute, 'restart');
    check('no question means no restart, and it is told', !mute.did().length && mute.told().length === 1);
    const down = logind({ refuse: () => new Error('gone') });
    check('a bus that ends during the restart is a success', (await runPower(down, 'restart')).ok && !down.told().length);
}
for (const [version, refusal] of [['257', BLOCKED_257], ['262', BLOCKED]]) {
    // Can* says yes all the same, for example when polkit remembers the password.
    const b = logind({ rows: (n) => (n > 1 ? [T3] : []), refuse: (m) => (m === 'Suspend' ? refusal : undefined) });
    check(`the refusal of systemd ${version} counts more than a yes`, (await runPower(b, 'suspend')).ok
        && b.asked().length === 1 && b.asked()[0][1].startsWith('"T3 Code" blocks sleep')
        && same(b.did(), [['Suspend', [true]], ['SuspendWithFlags', [16]]]) && !b.told().length, JSON.stringify(b.log));
    for (const can of ['yes', 'challenge', undefined]) {
        const nameless = logind({ rows: null, can, refuse: () => refusal });
        const r = await runPower(nameless, 'suspend');
        check(`${version}, Can* ${can}: one question and one notice when nothing names the app`, !r.ok
            && same(nameless.did().map(([m]) => m), ['Suspend', 'Suspend', 'SuspendWithFlags'])
            && same(nameless.asked().map(([, q]) => q), ['An app blocks sleep.\n\nSleep anyway?'])
            && same(nameless.told().map((n) => n[4]), ['An app blocks sleep.']), JSON.stringify(nameless.log));
    }
}
{
    // Another app appears each time the user answers.
    const OTHER = ['sleep', 'Other', 'Backup', 'block', 1000, 8];
    const b = logind({ rows: (n) => (n > 1 ? [T3, OTHER] : [T3]), can: 'inhibited' });
    check('a yes does not count for an app that came later', (await runPower(b, 'suspend')).ok && b.asked().length === 2
        && !b.asked()[0][1].includes('Other') && b.asked()[1][1].includes('"Other" blocks sleep: "Backup"') && b.did().length === 1, JSON.stringify(b.log));
    const many = logind({ rows: (n) => Array.from({ length: n }, (_, i) => ['sleep', `App ${i}`, '', 'block', 1, 1]), can: 'inhibited' });
    const r = await runPower(many, 'suspend');
    check('two questions are enough, then it says what blocks', r.told && many.asked().length === 2 && !many.did().length
        && many.told()[0][4] === '"App 0" blocks sleep.\n"App 1" blocks sleep.\n1 more app blocks sleep.', many.told()[0]?.[4]);
    const less = logind({ rows: (n) => (n > 1 ? [T3] : [T3, OTHER]), can: 'inhibited' });
    check('an app that is gone asks nothing again', (await runPower(less, 'suspend')).ok && less.asked().length === 1);
    // Something blocks it, but logind does not say what the second time.
    const lost = logind({ rows: (n) => (n > 1 ? undefined : [T3]), can: 'inhibited' });
    check('a yes for one app does not count for an unknown one', (await runPower(lost, 'suspend')).ok && lost.did().length === 1
        && same(lost.asked().map(([, q]) => q.split('\n')[0]), ['"T3 Code" blocks sleep: "Agents are working".', 'An app blocks sleep.']), JSON.stringify(lost.log));
    // The same, and Can* says yes. Only the refusal shows that something blocks it.
    const quiet = logind({ rows: (n) => (n > 1 ? undefined : [T3]), refuse: (m) => (m === 'Suspend' ? BLOCKED : undefined) });
    check('also when only the refusal tells of it', (await runPower(quiet, 'suspend')).ok
        && same(quiet.did().map(([m]) => m), ['Suspend', 'Suspend', 'SuspendWithFlags'])
        && same(quiet.asked().map(([, q]) => q.split('\n')[0]), ['"T3 Code" blocks sleep: "Agents are working".', 'An app blocks sleep.']), JSON.stringify(quiet.log));
    // A lock that came just before the call and is gone after the question.
    const brief = logind({ rows: (n) => (n === 2 ? [T3] : []), refuse: (m, n) => (m === 'Suspend' && n === 1 ? BLOCKED : undefined) });
    check('a lock that is gone asks nothing again', (await runPower(brief, 'suspend')).ok && brief.asked().length === 1
        && same(brief.did().map(([m]) => m), ['Suspend', 'Suspend']), JSON.stringify(brief.log));
}
{
    // The helper of the overview: the Core shows the questions.
    const run = async (b, id, yes = true) => {
        const questions = [];
        const r = await runPower(b, id, { confirm: async (q) => { questions.push(q); return yes; } });
        return { ...r, questions };
    };
    const free = logind();
    let r = await run(free, 'suspend', false);
    check('a free sleep also waits for the Core', same(r.questions, ['']) && r.cancelled && !free.did().length);
    r = await run(free, 'suspend');
    check('and runs after its yes', r.ok && same(free.did(), [['Suspend', [true]]]) && !free.asked().length);
    r = await run(logind(), 'restart');
    check('a restart always has a question', r.ok && same(r.questions, ['Restart the computer.']));
    const b = logind({ rows: [T3], refuse: (m) => (m === 'Suspend' ? BLOCKED : undefined) });
    r = await run(b, 'suspend');
    check('a blocked one has its own', r.ok && same(r.questions, ['"T3 Code" blocks sleep: "Agents are working".\n\nSleep anyway?'])
        && same(b.did(), [['SuspendWithFlags', [16]]]));
    const na = logind({ can: 'na' });
    r = await run(na, 'suspend');
    check('nothing is asked when it cannot work', !r.questions.length && r.told && na.told().length === 1);
}
{
    const broken = { uid: 1000, async call() { throw new Error('no bus'); } };
    const state = await readPower(broken);
    check('without logind a menu shows no notes and no grey entries', same(powerNotes(state), []));
}

finish();
