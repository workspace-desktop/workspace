// The window from start to result, and sending to a server on this computer.
// Run: python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/tools/workspace-check/tests/window.test.gjs
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import Soup from 'gi://Soup?version=3.0';

import { CHECKS, system } from '../lib/checks.js';
import { run, runAll, runCheck, stopAll } from '../lib/io.js';
import { sendReport } from '../lib/send.js';
import { checkWindow } from '../lib/window.js';
import { COMPUTERS } from './computers.js';

function check(result, name) {
    if (!result) throw new Error(name);
    print(`ok - ${name}`);
}
const wait = (ms) => new Promise((resolve) => GLib.timeout_add(0, ms, () => { resolve(); return GLib.SOURCE_REMOVE; }));
const until = async (test, name) => {
    for (let i = 0; i < 100 && !test(); i++) await wait(50);
    check(test(), name);
};

function* walk(widget) {
    yield widget;
    for (let c = widget.get_first_child(); c; c = c.get_next_sibling()) yield* walk(c);
}

const server = new Soup.Server();
let status = 200;
const requests = [];
server.add_handler('/api/check', (_s, msg) => {
    requests.push({ method: msg.get_method(), body: new TextDecoder().decode(msg.get_request_body().flatten().toArray()), agent: msg.get_request_headers().get_one('User-Agent'), type: msg.get_request_headers().get_one('Content-Type') });
    if (status === 302) msg.get_response_headers().append('Location', '/api/elsewhere');
    msg.set_status(status, null);
});
let followed = false;
server.add_handler('/api/elsewhere', (_s, msg) => { followed = true; msg.set_status(200, null); });
server.listen_local(0, Soup.ServerListenOptions.IPV4_ONLY);
const url = `http://127.0.0.1:${server.get_uris()[0].get_port()}/api/check`;

for (const [code, answer] of [[200, 'sent'], [204, 'sent'], [404, 'closed'], [503, 'closed'], [500, 'failed'], [302, 'failed']]) {
    status = code;
    check(await sendReport('{}', url) === answer, `${code}: ${answer}`);
}
check(!followed, 'It follows no redirect');
check(requests[0].method === 'POST' && requests[0].type === 'application/json' && requests[0].agent === 'Workspace hardware check', 'A plain POST');
check(await sendReport('{}', 'http://127.0.0.1:9/') === 'failed' && await sendReport('{}', 'no address') === 'failed', 'No server, no exception');

// A real process for one check, and one that takes too long.
const one = await runCheck(CHECKS.find((c) => c.id === 'graphics'));
check(['works', 'problem', 'untested'].includes(one.state) && one.data.cards, 'One check runs in its own process');
const slow = await runCheck({ id: 'drawing', ms: 1 });
check(slow.state === 'untested' && /No answer/.test(slow.detail), 'A check past its limit ends');

// Whatever a check started ends with it, also in a process group of its own.
const temp = GLib.dir_make_tmp('workspace-check-XXXXXX');
const text = (file) => { try { return new TextDecoder().decode(GLib.file_get_contents(file)[1]).trim(); } catch (e) { return ''; } };
const helper = async (name, then) => {
    const file = `${temp}/${name}`;
    const answer = run(['bash', '-c', `timeout 60 bash -c 'echo $$ > "$0"; exec sleep 60' "$0" & ${then}`, file], 1000, true);
    await until(() => text(file), `${name}: a helper runs`);
    const gone = () => !GLib.file_test(`/proc/${text(file)}`, GLib.FileTest.EXISTS);
    check(!gone(), `${name}: it would go on`);
    return { answer, gone };
};
const late = await helper('past the limit', 'wait');
check((await late.answer).timedOut, 'The limit ends the check');
await until(late.gone, 'and its helper');
const crash = await helper('a crash', 'sleep 0.5; kill -9 $$');
check(!(await crash.answer).ok, 'A check crashes');
await until(crash.gone, 'and its helper ends too');

Gtk.init();
const app = new Gtk.Application({ application_id: 'org.workspacedesktop.Check.Test', flags: Gio.ApplicationFlags.NON_UNIQUE });
app.register(null);
app.hold();
const io = COMPUTERS.laptop();
let played = 0;
let opened = null;
const win = checkWindow(app, {
    facts: () => system(io), play: async () => { played++; return true; }, open: (uri) => { opened = uri; }, send: (text) => sendReport(text, url),
    all: async (each) => {
        const results = {};
        for (const c of CHECKS) { results[c.id] = await c.run(io); each(c, results[c.id]); }
        return results;
    },
});
win.present();
// Every page stays built. The one on the screen is the newest.
const now = () => [...walk(win.child.visible_child)];
const button = (label, n = 0) => now().filter((w) => w instanceof Gtk.Button && w.label === label)[n];
const says = (text) => now().some((w) => w instanceof Gtk.Label && w.visible && w.label.includes(text));
const press = (label, n) => button(label, n).emit('clicked');
const narrow = (name) => check(win.child.visible_child.measure(Gtk.Orientation.HORIZONTAL, -1)[0] <= 420, `${name} fits 420 px`);

narrow('The start');
const start = button('Start');
press('Start');
check(!start.sensitive, 'A second press while the page fades starts nothing');
await until(() => says('The checks are done'), 'The checks run by themselves');
check(says('Intel card, graphics driver i915') && says('Problem') && says('Not tested'), 'Each check has its line and its state');
narrow('The list');
press('Next');
check(says('Touchpad gestures') && says('Microphone'), 'The questions fit the laptop');
narrow('The questions');
press('Play a sound');
check(played === 1, 'The button plays the sound');
button('Works').set_active(true);
button('Problem', 1).set_active(true);
press('Next');
narrow('The result');
check(says('You chose Problem.') && says('7 fine, 4 with a problem, 1 not there, 1 not tested'), 'The result names the problems');

const note = now().find((w) => w instanceof Gtk.TextView);
note.buffer.text = 'It hums.';
press('Show the report');
const shown = now().find((w) => w instanceof Gtk.Label && w.label.startsWith('{')).label;
const report = JSON.parse(shown);
check(report.answers.sound === 'works' && report.answers.microphone === 'problem' && report.answers.game === 'not tried' && report.note === 'It hums.', 'The report holds the answers and the note');
narrow('The report');

check(says('PostHog in the EU'), 'It says who gets the report');
for (const [code, words] of [[500, 'could not be sent'], [503, 'not open yet']]) {
    status = code;
    press('Send');
    await until(() => says(words), `${code}: it says so`);
    check(button('Send').sensitive && note.editable, 'and Send works again');
}
requests.length = 0;
status = 200;
press('Send');
await until(() => says('Sent. Thank you.'), 'It sends');
check(!button('Send').sensitive && !note.editable && requests.length === 1, 'only once');
check(requests[0].body === shown, 'It sends exactly what it shows');

const folder = GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_DOWNLOAD) ?? GLib.get_home_dir();
const reports = () => {
    const dir = GLib.Dir.open(folder, 0);
    const names = [];
    for (let name; (name = dir.read_name());) if (name.startsWith('workspace-hardware-check-')) names.push(name);
    return names;
};
const older = reports();
press('Save');
press('Save');
const saved = reports().filter((name) => !older.includes(name));
check(saved.length === 2, 'Two in one second are two files');
check(saved.every((name) => new TextDecoder().decode(GLib.file_get_contents(`${folder}/${name}`)[1]) === shown), 'Save writes the same text');
press('Open');
check(opened === 'https://github.com/workspace-desktop/workspace/issues/new', 'The issue page gets no report in its address');
win.destroy();

// Closing the window in the middle of the checks.
let answered = 0;
const all = runAll(() => { answered++; }, true);
const closing = await helper('the window closes', 'wait');
stopAll();
const before = answered;
check(await all === null && answered === before, 'No further check starts');
await until(closing.gone, 'and nothing runs on');
server.disconnect();
print('workspace-check window: all passed');
