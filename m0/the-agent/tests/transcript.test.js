import assert from 'node:assert/strict';
import { resolveTranscript } from '../transcript.js';

const targets = [
    ['thread', 'Workspace dev'], ['thread', 'Café fixes'], ['project', 'Workspace'], ['bot', 'Hal'],
    ['preset', 'Add to calendar'], ['preset', 'Copy the text'], ['preset', 'What is this?'],
    ['thread', 'Notes', '/Workspace'], ['thread', 'Notes', '/Trailer'], ['preset', 'Übersetzen'],
    ['thread', 'Menü'], ['project', 'Trailer'], ['bot', 'Bärbel'],
].map(([kind, title, path], id) => ({ kind, title, path, id }));
const cases = [
    ['send this to my workspace dev thread in t3 code', 0],
    ['get this to my grokbot hal. i want it to add that to my calender', 3, 'I want it to add that to my calender'],
    ['Send this to my Workspace dev thread, the button is in the wrong place', 0, 'The button is in the wrong place'],
    ['Grok Bot HAL: take a look.', 3, 'Take a look.'],
    ['Please send it to Hal', 3], ['my workspace dev', 0],
    ['thread Cafe fixes', 1],
    ['new thread in Workspace', 2], ['Project Workspace', 2], ['Trailer project', 11],
    ['Workspace notes', 7], ['Trailer Notes thread', 8], ['Notes', null, 'Notes'], ['Notes, type this', null, 'Notes, type this'],
    ['Copy the text', 5], ['Add to calendar', 4], ['Add this to my calendar', 4], ['What is this?', 6],
    ['Schick das an meinen Workspace Dev Thread in T3 Code', 0],
    ['Bitte schicke das an Hal. Trag das ein!', 3, 'Trag das ein!'],
    ['Gib das meinem Grok Bot Bärbel', 12], ['Schick das an Barbel', 12], ['Projekt Trailer', 11], ['an mein Projekt Trailer', 11],
    ['Menü', 10, 'Menü'], ['Vorlage Ubersetzen', 9], ['Kopiere den Text', 5], ['Text kopieren', 5],
    ['Was ist das?', 6], ['Zum Kalender hinzufügen', 4], ['Trag das in meinen Kalender ein', 4],
    ['An meinen Thread Menü, das ist falsch.', 10, 'Das ist falsch.'],
    ['in einem neuen Thread im Projekt Workspace', 2],
];
for (const [sentence, id, message = ''] of cases) {
    const draft = resolveTranscript(sentence, targets);
    assert.equal(draft.target?.id ?? null, id, sentence);
    assert.equal(draft.message, message, sentence);
    if (id === null) assert.deepEqual(draft.choices.map(t => t.id), [7, 8]);
}
for (const sentence of ['send to my missing thread', 'Halley', 'schick das an Mia']) {
    const draft = resolveTranscript(sentence, targets);
    assert(!draft.target && draft.query && draft.message === sentence);
}
const all = [...targets, ...['Test', 'Login', 'Website', 'Claude', 'Max', 'Mia', 'Work', 'Text', 'Music', 'Calendar',
    'Review', 'Bug', 'Button', 'Design', 'Settings'].map(title => ({ title, kind: ['Max', 'Mia'].includes(title) ? 'bot' : 'thread' }))];
const ordinary = [
    'the text is cut off', 'Was ist das für ein Fehler', 'This login button is too small', 'My website is down',
    'Max out the volume slider here', 'Claude is wrong about this', 'Sende das an Hal oder Mia',
    'send this to my workspace dev 2 thread', 'do not send this to Hal', 'Work was hectic today.',
    'Test this on the narrow screen', 'Login fails after restarting', 'My notes disappeared',
    'The website looks wrong', 'Where did the calendar go?', 'Review this code please',
    'This button does nothing', 'The settings reset again', 'Musik geht nicht', 'Was ist das hier?',
    'Die Website lädt nicht', 'Der Login ist kaputt', 'Meine Notizen sind weg', 'Max hat das schon erledigt',
    'Mia ist im Urlaub', 'Das Menü ist zu groß', 'This bug makes the app crash', 'The design is hard to read',
    'Copy the text from this second picture', 'Why is this button red?', 'My music stopped playing',
    'Give it to me straight', 'Thread safety is missing here', 'Bot answers come too late',
    'Send a notification when the login finishes', 'This is a test', 'Can you show me the website?',
    'Claude and Mia disagree', 'Send this to Hal and Mia', 'This login', 'The website', 'Das Menü',
];
for (const sentence of ordinary) {
    const draft = resolveTranscript(sentence, all);
    assert.equal(draft.target, null, sentence);
    assert.equal(draft.message, sentence, sentence);
}
// Not an address either, so the search does not open over the message.
for (const sentence of ['Thread safety is missing here', 'Bot answers come too late'])
    assert.equal(resolveTranscript(sentence, all).explicit, false, sentence);
assert.deepEqual(resolveTranscript('Sende das an Hal oder Mia', all).choices.map(t => t.title), ['Hal', 'Mia']);
assert.equal(resolveTranscript('Max out the volume slider here', all).choices[0].title, 'Max');
assert.equal(resolveTranscript('send this to my text thread', [{ kind: 'thread', title: 'Test' }]).target, null);
assert.equal(resolveTranscript('The build', [{ kind: 'thread', title: 'The build' }]).target.title, 'The build');
assert.equal(resolveTranscript('in thread Login, check this', all).message, 'Check this');
for (const sentence of ['Send this to my Cafè fixse', 'Workspce dev in T3 Code', 'Bitte an Workspcae Dev',
    'Send this to my workspace death thread, hello']) {
    const draft = resolveTranscript(sentence, targets);
    assert.equal(draft.target, null, sentence);
    assert.equal(draft.message, sentence);
    if (draft.explicit) {
        assert.equal(draft.choices.length, 3);
        assert.equal(draft.choices[0].id, sentence.includes('Cafè') ? 1 : 0);
    }
}
for (const address of ['Ask Workspace dev', 'to my Workspace dev thread', 'in thread Workspace dev']) {
    const draft = resolveTranscript(address + ', check it', targets);
    assert(draft.explicit && draft.target.id === 0 && draft.message === 'Check it', address);
}
const misheard = resolveTranscript('Send this to my workspace death thread, hello!', targets);
assert.equal(misheard.query, 'workspace death');
assert.equal(misheard.remainder, 'Hello!');
const pages = resolveTranscript('Send this to voice pages it is too wide', [...targets, { kind: 'thread', title: 'Voice page' }]);
assert(!pages.target && pages.choices[0].title === 'Voice page' && pages.remainder === 'It is too wide');
const build = resolveTranscript('Fix the build', [{ kind: 'thread', title: 'Fix the build' }]);
assert(build.target && !build.explicit && build.message === 'Fix the build');
// An ordinary sentence can have the form of an address. Never cut it.
for (const said of ['In this screenshot the main thread is stuck, can you fix it',
    'To me it looks like the render thread blocks here', 'Ask me three questions about this thread',
    'Ask the team if the project is late', 'Get this to work', 'Get it to compile again']) {
    const draft = resolveTranscript(said, targets);
    assert(!draft.target && !draft.explicit && draft.message === said && draft.remainder === undefined, said);
}
const other = resolveTranscript('Send this to my dentist, the project is late', targets);
assert(other.explicit && !other.target && other.message.endsWith('late') && other.remainder === undefined);
for (const joined of ['Send this to my workspace, Devthread. the button is in the wrong place.',
    'Send this to my Workspace dev-thread, the button is in the wrong place.']) {
    const draft = resolveTranscript(joined, targets);
    assert(draft.target?.id === 0 && draft.message === 'The button is in the wrong place.', joined);
}
assert.equal(resolveTranscript('The Devthread is slow', targets).message, 'The Devthread is slow');
console.log('Transcript tests passed.');
