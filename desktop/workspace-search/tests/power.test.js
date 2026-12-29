// node desktop/workspace-search/tests/power.test.js
//
// Sleep, restart and shut down against a pretend logind: what a menu and the question
// say about an app that blocks them, which call a yes makes on old and new versions
// of systemd, and that a failure always tells the user.
import { cleanText, powerNotes, powerQuestion, readAnswers, readPower, runPower } from '../power.js';
import { check, finish } from './harness.js';

const T3 = ['sleep', 'T3 Code', 'Agents are working', 'block', 1000, 5];
const DELAY = ['shutdown:sleep', 'NetworkManager', 'Turn off networks', 'delay', 0, 6];
const FILES = ['sleep:shutdown', 'Files', 'Copying 3 files.', 'block', 1000, 7];
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const error = (name, text) => new Error(`GDBus.Error:${name}: ${text}`);
const BLOCKED = error('org.freedesktop.login1.BlockedByInhibitorLock', 'Operation denied due to active block inhibitor');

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
    ['T3 Code blocks sleep: "Agents are working"']));
check('an app that blocks all gets one line', same(texts({ rows: [FILES] }),
    ['Files blocks sleep, restart and shutdown: "Copying 3 files"']));
check('a menu that only shuts down hears nothing about sleep', same(texts({ rows: [T3, FILES], can: { 'power-off': 'inhibited' } }),
    ['Files blocks shutdown: "Copying 3 files"']));
check('several apps: two names and a number', same(texts({
    rows: [T3, FILES, ['sleep', 'A', '', 'block', 1, 1], ['shutdown', 'B', '', 'block-weak', 1, 1], T3],
}), ['T3 Code blocks sleep: "Agents are working"', 'Files blocks sleep, restart and shutdown: "Copying 3 files"',
    '2 more apps block sleep, restart and shutdown']));
check('one more app is singular', texts({ rows: [T3, FILES, ['sleep', 'A', '', 'block', 1, 1]] }).at(-1) === '1 more app blocks sleep');
check('an app without a name or a reason', same(texts({ rows: [['sleep', '\u202e', '', 'block', 1, 1]] }), ['An app blocks sleep']));
// logind says yes when the lock does not count for this user, "block-weak" of their own app for example.
check('a lock that does not count says nothing', same(texts({ rows: [T3], can: { suspend: 'yes' } }), []));
check('a delay blocks nothing', same(texts({ rows: [DELAY] }), []));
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
        did: () => log.filter(([m]) => !/^(Can|List|Confirm|Notify)/.test(m)),
        asked: () => log.filter(([m]) => m === 'Confirm').map(([, v]) => v),
        told: () => log.filter(([m]) => m === 'Notify').map(([, v]) => v),
        gone: (e) => e.message === 'gone',
        async call(bus, name, path, iface, method, args) {
            log.push([method, args?.values]);
            count[method] = (count[method] ?? 0) + 1;
            if (method === 'ListInhibitors') return [typeof rows === 'function' ? rows(count[method]) : rows];
            if (method === 'ListSessions') return [SESSIONS.slice(0, 1)];
            if (method.startsWith('Can')) return [can];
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
        && same(b.asked(), [['Sleep', 'T3 Code blocks sleep: "Agents are working".\n\nSleep anyway?']])
        && same(b.did(), [['SuspendWithFlags', [16]]]), JSON.stringify(b.log));
    for (const answer of ['cancel', 'timeout']) {
        const no = logind({ rows: [T3], can: 'inhibited', answer });
        const r = await runPower(no, 'suspend', { title: 'Sleep' });
        check(`${answer} does nothing`, r.cancelled && !no.did().length && !no.told().length);
    }
    const off = logind({ rows: [FILES], can: 'inhibited' });
    await runPower(off, 'power-off', { title: 'Shut down' });
    check('shut down names only what it is about', off.asked()[0][1] === 'Files blocks shutdown: "Copying 3 files".\n\nShut down the computer anyway?'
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
    // The app starts between the question and the call.
    const b = logind({ rows: (n) => (n > 1 ? [FILES] : []), refuse: (m) => (m === 'Reboot' ? BLOCKED : undefined) });
    check('an app that starts to block after the question is asked about too', (await runPower(b, 'restart')).ok
        && b.asked().length === 2 && b.asked()[1][1].startsWith('Files blocks restart')
        && same(b.did(), [['Reboot', [true]], ['RebootWithFlags', [16]]]), JSON.stringify(b.log));
    const stuck = logind({ rows: [T3], can: 'inhibited', refuse: () => BLOCKED });
    check('it never asks forever', !(await runPower(stuck, 'suspend')).ok && stuck.asked().length === 1 && stuck.told().length === 1);
}
{
    const b = logind({ rows: [T3], can: 'inhibited', refuse: () => error('org.freedesktop.DBus.Error.AccessDenied', 'Permission denied') });
    await runPower(b, 'suspend');
    check('a refused password is told', same(b.told()[0].slice(3, 5), ['The computer did not go to sleep',
        'T3 Code blocks sleep: "Agents are working".\nGoing on needs the administrator password.']), b.told()[0]?.[4]);
    const odd = logind({ refuse: () => error('org.freedesktop.login1.OperationInProgress', 'There is <b>already</b> a shutdown') });
    await runPower(odd, 'suspend');
    check('any other refusal is told in the words of the system, without markup',
        odd.told()[0][4] === 'The system answered: "There is ‹b›already‹/b› a shutdown"', odd.told()[0][4]);
    const na = logind({ can: 'na' });
    await runPower(na, 'suspend');
    check('a computer that cannot sleep says so', !na.did().length && na.told()[0][4] === 'This computer cannot sleep.');
    const mute = logind({ answer: new Error('no Core') });
    await runPower(mute, 'restart');
    check('no question means no restart, and it is told', !mute.did().length && mute.told().length === 1);
    const down = logind({ refuse: () => new Error('gone') });
    check('a bus that ends during the restart is a success', (await runPower(down, 'restart')).ok && !down.told().length);
}
{
    const b = logind({ rows: [T3], can: 'inhibited' });
    check('the Core gets the question', same(await powerQuestion(b, 'suspend'),
        { body: 'T3 Code blocks sleep: "Agents are working".\n\nSleep anyway?', blocked: true }));
    check('and nothing for a free sleep', await powerQuestion(logind(), 'suspend') === null);
    check('a restart always has one', same(await powerQuestion(logind(), 'restart'), { body: 'Restart the computer.', blocked: false }));
    const na = logind({ can: 'na' });
    check('nothing is left to do when it cannot work', same(await powerQuestion(na, 'suspend'), {}) && na.told().length === 1);
    await runPower(b, 'suspend', { confirmed: true, skip: true });
    check('--anyway goes on without asking', !b.asked().length && same(b.did(), [['SuspendWithFlags', [16]]]));
    const late = logind({ rows: [FILES], can: 'inhibited', refuse: (m) => (m === 'Reboot' ? BLOCKED : undefined) });
    await runPower(late, 'restart', { confirmed: true });
    check('--confirmed does not skip an app nobody was told about', same(late.did(), [['Reboot', [true]]])
        && late.told()[0][4] === 'Files blocks restart: "Copying 3 files".', late.told()[0]?.[4]);
}
{
    const broken = { uid: 1000, async call() { throw new Error('no bus'); } };
    const state = await readPower(broken);
    check('without logind a menu shows no notes and no grey entries', same(powerNotes(state), []));
}

finish();
