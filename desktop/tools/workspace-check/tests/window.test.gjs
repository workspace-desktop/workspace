// The window from start to result, and sending to a server on this computer.
// Run: python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/tools/workspace-check/tests/window.test.gjs
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import Soup from 'gi://Soup?version=3.0';

import { CHECKS, system } from '../lib/checks.js';
import { STATE, run, runAll, runCheck, stopAll } from '../lib/io.js';
import { sendReport } from '../lib/send.js';
import { Trial, forgetSleep, lastSleep, playBack, record } from '../lib/try.js';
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

// A sound out of a made-up microphone goes back to a made-up speaker, byte for byte.
const path = GLib.getenv('PATH');
const program = (name, script) => { GLib.file_set_contents(`${temp}/${name}`, `#!/bin/sh\n${script}\n`); GLib.chmod(`${temp}/${name}`, 0o755); };
GLib.setenv('PATH', `${temp}:${path}`, true);
// 0x4000 is half as loud as it gets.
program('pw-record', `yes '' | tr '\\n' '\\100' | tr '\\100' '@'`);
program('pw-play', `cat > ${temp}/played`);
const levels = [];
const voice = await record(1, (level) => levels.push(level), new Trial());
check(voice.sound.length === 32000 && voice.loudest > 0.49 && voice.loudest < 0.52 && levels.length >= 10, `It records a second (${voice.sound.length} bytes, ${voice.loudest})`);
check(await playBack(voice.sound, new Trial()), 'and plays it');
check(GLib.file_get_contents(`${temp}/played`)[1].length === 32000, 'as long as it was');
program('pw-record', 'exec sleep 60');
check((await record(0.1, () => {}, new Trial())).sound === null, 'A microphone that gives nothing ends');
program('pw-record', 'exit 1');
check((await record(0.1, () => {}, new Trial())).sound === null, 'and so does a program that fails');
program('pw-record', `echo $$ > ${temp}/recorder; exec sleep 60`);
const left = new Trial();
const cut = record(60, () => {}, left);
await until(() => text(`${temp}/recorder`), 'It records');
left.stop();
check((await cut).sound === null, 'and ends when the person leaves the page');
await until(() => !GLib.file_test(`/proc/${text(`${temp}/recorder`)}`, GLib.FileTest.EXISTS), 'together with its program');
GLib.setenv('PATH', path, true);

// The note of a sleep test that never ended.
check(lastSleep() === null, 'No sleep test, no note');
const boot = text('/proc/sys/kernel/random/boot_id');
GLib.mkdir_with_parents(STATE, 0o700);
for (const [id, result] of [[boot, 'closed'], ['another start', 'no wake']]) {
    GLib.file_set_contents(`${STATE}/check-sleep.json`, JSON.stringify({ boot: id, at: '2026-12-29T19:32:00.000Z' }));
    check(lastSleep().result === result, `A note from ${id === boot ? 'this' : 'another'} start of the computer: ${result}`);
}
forgetSleep();
check(lastSleep() === null, 'The note is gone');

Gtk.init();
const app = new Gtk.Application({ application_id: 'org.workspacedesktop.Check.Test', flags: Gio.ApplicationFlags.NON_UNIQUE });
app.register(null);
app.hold();
const io = COMPUTERS.laptop();
let played = 0;
let opened = null;
let forgotten = 0;
let slept = { result: 'woke', by_itself: true, seconds: 38, lost: [], back: ['network', 'sound', 'screens'] };
// Holds a test until it is let go.
let hold = null;
let mine = null;
let heard = { sound: new Uint8Array(4), loudest: 0.4 };
let locked = 0;
const services = {
    hear: async (_s, level, trial) => { mine = trial; level(0.4); await hold; return heard; }, back: async () => { played++; return true; }, lock: async () => { locked++; return true; },
    sleep: async (tell, trial) => { mine = trial; tell('awake'); await hold; return slept; },
    unfinished: () => null, forget: () => { forgotten++; }, elsewhere: false,
    facts: () => system(io), play: async () => { played++; return true; }, open: (uri) => { opened = uri; }, send: (text) => sendReport(text, url),
    all: async (each) => {
        const results = {};
        for (const c of CHECKS) { results[c.id] = await c.run(io); each(c, results[c.id]); }
        return results;
    },
};
let win = checkWindow(app, services);
win.present();
let stack = [...walk(win)].find((w) => w instanceof Gtk.Stack);
// The page and what is around it.
const now = () => [...walk(win.titlebar), ...walk(stack.visible_child), ...[...walk(win.child)].filter((w) => !w.is_ancestor(stack))];
const find = (label) => now().find((w) => w instanceof Gtk.Button && w.visible && (w.tooltip_text === label || [...walk(w)].some((l) => l instanceof Gtk.Label && l.label === label)));
const says = (text) => now().some((w) => w instanceof Gtk.Label && w.visible && w.label.includes(text));
const button = find;
const press = (label) => { const b = find(label); if (!b) throw new Error(`no button ${label}`); b.emit('clicked'); };
const narrow = (name) => { const need = [win.titlebar, win.child].map((w) => w.measure(Gtk.Orientation.HORIZONTAL, -1)[0]); check(Math.max(...need) <= 420, `${name} fits 420 px (${need})`); };
const bar = now().find((w) => w instanceof Gtk.ProgressBar);

narrow('The start');
check(!button('Back') && !button('Forward') && bar.visible && bar.opacity === 0, 'The start leads only to the checks');
const first = stack.visible_child;
press('Start');
check(!first.can_target, 'A second press while the page fades starts nothing');
await until(() => says('5 problems found'), 'The checks run by themselves');
check(says('Intel UHD Graphics 620') && says('Older apps cannot open') && says('Lenovo ThinkPad T480') && says('No crash'), 'Each check has its tile and its state');
narrow('The tiles');
check(button('Back').sensitive && button('Forward').sensitive && !button('Skip all') && bar.fraction === 0.5, 'The title bar leads on and back');
press('Back');
check(says('What works on this computer?') && button('Check again') && !button('Back').sensitive, 'Back to the start');
press('Forward');

// Behind each tile are its details.
const tile = (title) => now().find((w) => w.accessible_role === Gtk.AccessibleRole.BUTTON && !(w instanceof Gtk.Button) && [...walk(w)].some((l) => l instanceof Gtk.Label && l.label === title));
const enter = (w) => {
    const all = w.observe_controllers();
    return Array.from({ length: all.get_n_items() }, (_, i) => all.get_item(i)).find((c) => c instanceof Gtk.EventControllerKey).emit('key-pressed', Gdk.KEY_Return, 0, 0);
};
for (const c of CHECKS) {
    check(tile(c.title)?.focusable && enter(tile(c.title)), `${c.title} opens`);
    check(says('This page is only for you.') && win.titlebar.title_widget.label === c.title && bar.fraction === 0.5, 'and shows its details');
    narrow(c.title);
    press('Back');
}
enter(tile('Network'));
check(says('192.168.7.1') && says('Quad9, 9.9.9.9'), 'The details of the network have the router and the servers');
check(now().every((w) => !(w instanceof Gtk.Label) || !w.get_selection_bounds()[0]), 'and none of it is selected');
press('Back');
check(win.focus_widget === tile('Network'), 'Back leads to the same tile');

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
// Nothing on a page may move, whatever the test has to say. The answers are at the same height on every page.
const places = () => {
    const content = stack.visible_child.child.child;
    return [1080, 420].map((width) => {
        content.measure(Gtk.Orientation.VERTICAL, width);
        content.size_allocate(new Gdk.Rectangle({ width, height: Math.max(700, content.measure(Gtk.Orientation.VERTICAL, width)[1]) }), -1);
        return ['Yes', 'No'].map((name) => Math.round(find(name).compute_bounds(content)[1].get_y()));
    }).join(' ');
};
const sound = places();
press('Yes');
check(says('Does the microphone work?'), 'An answer leads to the next question');
let still = places();
check(still.split(' ')[0] === sound.split(' ')[0], `with the answers in the same place (${sound}, ${still})`);
press('Record');
await until(() => says('Did you hear yourself?'), 'It records and plays back');
check(places() === still, `and nothing moves (${still}, ${places()})`);
check(!button('Record again').has_css_class('suggested-action') && mine.over, 'and the test is not the next step any more');
// Somebody who goes on in the middle of a test.
let go;
hold = new Promise((resolve) => { go = resolve; });
const [times, first3] = [played, mine];
press('Record again');
check(mine !== first3 && !mine.over && !button('Record again').sensitive, 'It records again');
press('Forward');
check(mine.over, 'Another page ends the recording');
hold = null;
go();
press('Back');
await until(() => says('Does the microphone work?'), 'Back to the microphone');
check(played === times && button('Record again').sensitive, 'and nothing is played');
heard = { sound: new Uint8Array(4), loudest: 0 };
press('Record again');
await until(() => says('only silence'), 'It tells when a microphone is muted');
check(places() === still, 'and nothing moves');
press('Back');
press('Back');
check(says('5 problems found') && says('Intel UHD Graphics 620'), 'Back leads to the tiles again');
press('Forward');
check(button('Yes').has_css_class('chosen') && Math.abs(bar.fraction - (0.5 + 0.5 / 11)) < 1e-6, 'and the answer is still there');
press('Forward');
press('Back');
check(button('Yes').has_css_class('chosen'), 'The arrows change no answer');
press('Yes');
press('No');
press('Skip all');
await until(() => says('6 problems found'), 'The result');
check(!button('Forward').sensitive && !button('Skip all') && bar.fraction === 1, 'The result is the end');
check(button('Send report') && !button('Send report').is_ancestor(win.titlebar), 'and the way to send it is on the page');
narrow('The result');
check(says('The microphone does not work') && says('This was your answer.') && says('Tell us more under "What went wrong?".') && says('it does not run.') && says('When you are done here, log out and in again.') && says('5 checks and 1 answer show a problem. 9 checks are fine. You answered 2 of 10 questions.'), 'It names the problems');
check(says('What went wrong?') && button('Get help on GitHub'), 'It offers help');
check(says('Intel UHD Graphics 620, Mesa 26.0.3') && says('1 May 2026'), 'It says in words what is in the report');

let note = now().find((w) => w instanceof Gtk.TextView);
note.buffer.text = 'It hums.';
press('Answer the other 8');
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
check(report.tests.microphone.result === 'silent' && !report.tests.sleep, 'The report holds what the microphone test found');
check(report.answers.sound === 'works' && report.answers.microphone === 'problem' && report.answers.game === 'not tried' && report.note === 'It hums.', 'The report holds the answers and the note');
narrow('The exact text');

check(says('PostHog, a statistics service, keeps it on servers in the EU') && says('what you write under "What went wrong?"') && says('no serial number'), 'It says who gets the report');
for (const [code, words] of [[500, 'could not be sent'], [503, 'not open yet']]) {
    status = code;
    press('Send report');
    await until(() => says(words), `${code}: it says so`);
    check(button('Send report').sensitive && note.editable, 'and Send works again');
}
requests.length = 0;
status = 200;
press('Send report');
await until(() => says('Sent. Thank you.'), 'It sends');
check(!button('Send report').sensitive && !note.editable && requests.length === 1, 'only once');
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
press('Get help on GitHub');
check(opened === 'https://github.com/workspace-desktop/workspace/discussions/new?category=q-a', 'The page for questions gets no report in its address');
check(forgotten > 0, 'A sent report needs no note about the sleep any more');
press('Check again');
await until(() => says('5 problems found') && button('Answer 10 questions'), 'It can check again right from the problems');
win.destroy();

// The next window after a computer that did not wake up.
services.unfinished = () => ({ at: '2026-12-29T12:00:00.000Z', result: 'no wake' });
services.elsewhere = true;
win = checkWindow(app, services);
win.present();
stack = [...walk(win)].find((w) => w instanceof Gtk.Stack);
await until(() => says('The last sleep test did not end. The computer had to be started again. It began on 29 December'), 'It tells about the sleep test');
check(says('This is another desktop'), 'and that this is not Workspace');
press('Start');
await until(() => says('5 problems found'), 'It checks');
press('Answer 10 questions');
for (const word of ['Not tried', 'Not tried', 'Not tried']) press(word);
await until(() => says('Can you lock the screen'), 'The question about the lock');
press('Lock the screen');
await until(() => locked === 1, 'locks it');
press('Yes');
await until(() => says('Does it wake up well after sleep?') && says('had to be started again'), 'The question about sleep knows what happened');
still = places();
hold = new Promise((resolve) => { go = resolve; });
press('Try it again');
await until(() => says('It is awake again.'), 'It says when the computer is awake again');
check(places() === still, 'and nothing moves');
press('Back');
check(mine.over, 'Another page ends the test');
press('Forward');
hold = null;
go();
await until(() => says('It slept for 38 seconds.') || says('The computer had to be started again'), 'The page is there again');
press('Try it again');
await until(() => says('It slept for 38 seconds. The picture, the sound and the network are back.'), 'It can be tried again');
slept = { result: 'held off', by: [{ who: 'T3 Code', why: 'Agents are working' }], by_itself: null, seconds: null, lost: [] };
press('Try it again');
await until(() => says('T3 Code keeps this computer awake: "Agents are working".'), 'It names the app that keeps the computer awake');
check(places() === still, 'and nothing moves');
slept = { result: 'woke', by_itself: false, seconds: 95, lost: ['network', 'screens'] };
press('Try it again');
await until(() => says('It slept for 95 seconds, until somebody woke it. Not back yet: a screen and the network.'), 'It tells what is not back');
press('No');
press('Skip all');
await until(() => says('6 problems found') && says('It does not wake up well'), 'It is one of the problems');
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
