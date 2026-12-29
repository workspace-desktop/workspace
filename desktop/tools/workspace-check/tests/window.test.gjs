// The window from start to result, and sending to a server on this computer.
// Run: python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/tools/workspace-check/tests/window.test.gjs
import Gdk from 'gi://Gdk?version=4.0';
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
const stack = [...walk(win)].find((w) => w instanceof Gtk.Stack);
// The page and what is around it.
const now = () => [...walk(win.titlebar), ...walk(stack.visible_child), ...walk(win.child).filter((w) => !w.is_ancestor(stack))];
const button = (label) => now().find((w) => w instanceof Gtk.Button && w.visible && (w.tooltip_text === label || [...walk(w)].some((l) => l instanceof Gtk.Label && l.label === label)));
const says = (text) => now().some((w) => w instanceof Gtk.Label && w.visible && w.label.includes(text));
const press = (label) => button(label).emit('clicked');
const narrow = (name) => { const need = [win.titlebar, win.child].map((w) => w.measure(Gtk.Orientation.HORIZONTAL, -1)[0]); check(Math.max(...need) <= 420, `${name} fits 420 px (${need})`); };
const bar = now().find((w) => w instanceof Gtk.ProgressBar);

narrow('The start');
check(!button('Back') && !button('Forward') && !bar.visible, 'The start leads only to the checks');
const first = stack.visible_child;
press('Start');
check(!first.can_target, 'A second press while the page fades starts nothing');
await until(() => says('5 problems found'), 'The checks run by themselves');
check(says('Intel UHD Graphics 620') && says('Older apps cannot open') && says('Not tested'), 'Each check has its tile and its state');
narrow('The tiles');
check(button('Back').sensitive && button('Forward').sensitive && !button('Skip all') && bar.visible, 'The title bar leads on and back');
press('Back');
check(says('What works on this computer?') && button('Check again') && !button('Back').sensitive, 'Back to the start');
press('Forward');

// The grid folds up, and no tile lies on another one.
const grid = now().find((w) => w.layout_manager?.constructor.name.includes('Bento') && w.observe_children().get_n_items() === CHECKS.length);
for (const [width, columns] of [[1032, 4], [600, 2], [372, 1]]) {
    const [height] = grid.measure(Gtk.Orientation.VERTICAL, width);
    grid.size_allocate(new Gdk.Rectangle({ width, height }), -1);
    const tiles = [];
    for (let t = grid.get_first_child(); t; t = t.get_next_sibling()) tiles.push(t.compute_bounds(grid)[1]);
    const on = (a, b) => a.get_x() < b.get_x() + b.get_width() && b.get_x() < a.get_x() + a.get_width() && a.get_y() < b.get_y() + b.get_height() && b.get_y() < a.get_y() + a.get_height();
    check(new Set(tiles.map((t) => t.get_x())).size === columns && tiles.every((t) => t.get_x() + t.get_width() <= width && t.get_y() + t.get_height() <= height)
        && !tiles.some((a, i) => tiles.slice(i + 1).some((b2) => on(a, b2))), `${width} px: ${columns} columns`);
}

press('Answer 10 questions');
check(says('Do you hear the sound?') && says('Question 1 of 10'), 'One question at a time');
narrow('A question');
press('Play');
check(played === 1, 'The button plays the sound');
press('Yes');
check(says('Can others hear you?'), 'An answer leads to the next question');
press('Back');
press('Back');
check(says('5 problems found') && says('Intel UHD Graphics 620'), 'Back leads to the tiles again');
press('Forward');
check(button('Yes').has_css_class('chosen') && Math.abs(bar.fraction - 2 / 11) < 1e-6, 'and the answer is still there');
press('Forward');
press('Back');
check(button('Yes').has_css_class('chosen'), 'The arrows change no answer');
press('Yes');
press('No');
press('Skip all');
await until(() => says('6 problems found'), 'The result');
check(!button('Forward').sensitive && !button('Skip all') && !bar.visible, 'The result is the end');
narrow('The result');
check(says('Can others hear you? You said no.') && says('13 checks: 7 fine, 5 with a problem, 1 not tested. You answered 2 of 10 questions.'), 'It names the problems');
check(says('What went wrong?') && button('Get help on GitHub'), 'It offers help');
check(says('Intel UHD Graphics 620, Mesa 26.0.3') && says('1 May 2026'), 'It says in words what is in the report');

let note = now().find((w) => w instanceof Gtk.TextView);
note.buffer.text = 'It hums.';
press('Answer 8 open questions');
check(says('Question 3 of 10'), 'From the result to the first open question');
press('Skip all');
await until(() => says('6 problems found'), 'and back again');
press('Show the checks');
check(says('Intel UHD Graphics 620'), 'From the result to the tiles');
press('Forward');
press('Skip all');
await until(() => says('6 problems found'), 'and back');
note = now().find((w) => w instanceof Gtk.TextView);
check(note.buffer.text === 'It hums.', 'with the text as it was');
press('Show the exact text');
const shown = now().find((w) => w instanceof Gtk.Label && w.label.startsWith('{')).label;
const report = JSON.parse(shown);
check(report.answers.sound === 'works' && report.answers.microphone === 'problem' && report.answers.game === 'not tried' && report.note === 'It hums.', 'The report holds the answers and the note');
narrow('The exact text');

check(says('PostHog keeps it in the EU'), 'It says who gets the report');
for (const [code, words] of [[500, 'could not be sent'], [503, 'not open yet']]) {
    status = code;
    press('Send the report');
    await until(() => says(words), `${code}: it says so`);
    check(button('Send the report').sensitive && note.editable, 'and Send works again');
}
requests.length = 0;
status = 200;
press('Send the report');
await until(() => says('Sent. Thank you.'), 'It sends');
check(!button('Send the report').sensitive && !note.editable && requests.length === 1, 'only once');
check(requests[0].body === shown, 'It sends exactly what it shows');

const folder = GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_DOWNLOAD) ?? GLib.get_home_dir();
const reports = () => {
    const dir = GLib.Dir.open(folder, 0);
    const names = [];
    for (let name; (name = dir.read_name());) if (name.startsWith('workspace-hardware-check-')) names.push(name);
    return names;
};
const older = reports();
press('Save as a file');
press('Save as a file');
const saved = reports().filter((name) => !older.includes(name));
check(saved.length === 2, 'Two in one second are two files');
check(saved.every((name) => new TextDecoder().decode(GLib.file_get_contents(`${folder}/${name}`)[1]) === shown), 'Save writes the same text');
press('Get help on GitHub');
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
