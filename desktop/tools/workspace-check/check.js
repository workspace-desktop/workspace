// The hardware check: which parts of this computer work with Workspace.
//
//   run-check.sh          the window
//   run-check.sh --cli    the checks as text, without a window and the questions
//   run-check.sh --json   the report they would make
//
// --one <id> runs a single check and prints its result. The other three start one such
// process for each check (lib/io.js). Problems it finds do not change the exit code.

import GLib from 'gi://GLib';
import System from 'system';

import { CHECKS, STATES, system } from './lib/checks.js';
import { io, runAll, stopAll } from './lib/io.js';
import { buildReport, reportText } from './lib/report.js';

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
    print(reportText(buildReport({ facts: await system(io), results: await runAll() })).trimEnd());
} else if (mode === '--cli') {
    const width = Math.max(...CHECKS.map((c) => c.title.length));
    await runAll((check, r) => print(`${STATES[r.state].padEnd(10)}  ${check.title.padEnd(width)}  ${r.detail}`));
} else if (mode) {
    printerr('Usage: run-check.sh [--cli | --json]');
    System.exit(2);
} else {
    await (await import('./lib/window.js')).main();
}
