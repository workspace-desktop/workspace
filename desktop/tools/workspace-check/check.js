// The hardware check: which parts of this computer work with Workspace.
//
//   workspace-check          the window, or the text when there is no desktop
//   workspace-check --cli    the checks as text, without the questions
//   workspace-check --json   the report they would make
//
// --one <id> runs a single check and prints its result. The other three start one such
// process for each check (lib/io.js). Problems it finds do not change the exit code.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import { CHECKS, STATES, system } from './lib/checks.js';
import { io, runAll, stopAll } from './lib/io.js';
import { buildReport, reportText } from './lib/report.js';
import { sendReport } from './lib/send.js';
import { sleepWords, stop } from './lib/tiles.js';
import { forgetSleep, lastSleep } from './lib/try.js';

/** The report without the window, with a sleep test in it that never ended. */
async function reportOf(results, asleep = lastSleep()) {
    return reportText(buildReport({ facts: await system(io), results, answers: asleep?.result === 'no wake' ? { sleep: 'problem' } : {},
        tests: asleep ? { sleep: { result: asleep.result } } : {} }));
}

/** The checks as text. In a terminal it also offers to send the report. */
async function text() {
    print('This takes about ten seconds. To test the network, it asks whether your router and servers of Cloudflare, Quad9 and Google answer.\n');
    const width = Math.max(...CHECKS.map((c) => c.title.length));
    const results = await runAll((check, r) => {
        print(`${STATES[r.state].padEnd(10)}  ${check.title.padEnd(width)}  ${r.detail}`);
        if (r.next) print(`${' '.repeat(width + 14)}${stop(r.next)}`);
    });
    const asleep = lastSleep();
    if (asleep) print(`\n${sleepWords(asleep)}`);
    const terminal = [0, 1].every((fd) => /^\/dev\/(pts\/|tty)/.test(io.link(`/proc/self/fd/${fd}`) ?? ''));
    if (!terminal) return;
    const report = await reportOf(results, asleep);
    const keys = new Gio.DataInputStream({ base_stream: Gio.File.new_for_path('/dev/stdin').read(null) });
    // Not the reader that waits: Ctrl+C would not get through.
    const line = () => new Promise((resolve) => keys.read_line_async(GLib.PRIORITY_DEFAULT, null, (k, res) => {
        try { resolve(k.read_line_finish_utf8(res)[0]?.trim().toLowerCase()); } catch (e) { resolve(''); }
    }));
    print('\nThe report gives the Workspace project your hardware and these results. It holds no name, no address and no serial number.\n'
        + 'PostHog, a statistics service, keeps it on servers in the EU.');
    for (;;) {
        print('Send it? y sends it, s shows its exact text, and Enter ends without sending.');
        const answer = await line();
        if (answer === 's') { print(report); continue; }
        if (answer !== 'y') return;
        const sent = await sendReport(report);
        if (sent === 'sent') forgetSleep();
        print({ sent: 'Sent. Thank you.', closed: 'Reports are not open yet. "workspace-check --json > report.json" saves it to a file.' }[sent]
            ?? 'The report could not be sent. "workspace-check --json > report.json" saves it to a file.');
        return;
    }
}

const [mode] = ARGV;
if (mode !== '--one') {
    // Ctrl+C and a logout reach only this process. The checks run in sessions of their own.
    const onSignal = await import('gi://GLibUnix').then((m) => m.default.signal_add).catch(() => null) ?? GLib.unix_signal_add;
    for (const signal of [1, 2, 15]) onSignal(GLib.PRIORITY_HIGH, signal, () => { stopAll(); System.exit(128 + signal); });
}
if (mode === '--one') {
    const check = CHECKS.find((c) => c.id === ARGV[1]);
    if (!check) System.exit(2);
    io.moving = ARGV[2] === 'moving';
    print(JSON.stringify(await check.run(io)));
} else if (mode === '--json') {
    print((await reportOf(await runAll())).trimEnd());
} else if (mode === '--cli') {
    await text();
} else if (mode) {
    printerr('Usage: workspace-check [--cli | --json]');
    System.exit(2);
} else {
    await (await import('./lib/window.js')).main();
}
