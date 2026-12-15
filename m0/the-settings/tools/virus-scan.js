// Runs one virus scan as a background service of the user, started by the Virus
// scanning page or its timer, so a scan keeps going when Settings closes.
//   gjs -m virus-scan.js [--scheduled] [FOLDER ...]
// Without folders it scans the ones chosen in Settings. It only reads files and writes
// its own progress and result. It never moves or deletes what it finds.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import * as Scan from '../lib/security/scan.js';

const PIECE = 64 * 1024;
const scheduled = ARGV.includes('--scheduled');
const folders = Scan.cleanFolders(ARGV.filter((a) => a !== '--scheduled'));

let cancelled = false;
const children = new Set();

// Every program gets an argument list. Nothing goes through a shell.
const spawn = (argv, flags = 0) => {
    const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDOUT_PIPE | flags });
    launcher.setenv('LC_ALL', 'C', true);
    const child = launcher.spawnv(argv);
    children.add(child);
    return child;
};

const exit = (child) => new Promise((resolve) => child.wait_async(null, (c, res) => {
    try { c.wait_finish(res); } catch (e) { /* the status below says it */ }
    children.delete(c);
    resolve(c.get_if_exited() ? c.get_exit_status() : 255);
}));

const readAll = async (stream, onBytes) => {
    for (;;) {
        const bytes = await new Promise((resolve, reject) => stream.read_bytes_async(
            PIECE, GLib.PRIORITY_DEFAULT, null, (s, res) => {
                try { resolve(s.read_bytes_finish(res)); } catch (e) { reject(e); }
            }));
        if (bytes.get_size() === 0) return;
        onBytes(bytes);
    }
};

/** How many files `find` lists. */
const countFiles = async (args) => {
    let n = 0;
    const child = spawn([...args, '-printf', '.'], Gio.SubprocessFlags.STDERR_SILENCE);
    await readAll(child.get_stdout_pipe(), (b) => { n += b.get_size(); });
    await exit(child);
    return n;
};

const serviceAnswers = async () => {
    if (!GLib.find_program_in_path('clamdscan')) return false;
    // Right after sign-in the service may still be loading its definitions.
    const child = spawn(['clamdscan', '--ping', scheduled ? '15:2' : '1'], Gio.SubprocessFlags.STDERR_SILENCE);
    await readAll(child.get_stdout_pipe(), () => {});
    return await exit(child) === 0;
};

const ownName = () => Gio.DBus.session.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus',
    'org.freedesktop.DBus', 'RequestName', new GLib.Variant('(su)', [Scan.BUS_NAME, 4]),
    null, Gio.DBusCallFlags.NONE, -1, null).deepUnpack()[0] === 1;

const notify = (found) => new Promise((resolve) => {
    const body = `${found === 1 ? 'ClamAV reports 1 file.' : `ClamAV reports ${found} files.`} `
        + 'Open Settings, Virus scanning, to see what to do. Nothing was deleted.';
    Gio.DBus.session.call('org.freedesktop.Notifications', '/org/freedesktop/Notifications',
        'org.freedesktop.Notifications', 'Notify',
        new GLib.Variant('(susssasa{sv}i)', ['Settings', 0, 'security-high-symbolic',
            'Virus scan found something', body, [], {}, -1]),
        null, Gio.DBusCallFlags.NONE, 5000, null, (bus, res) => {
            try { bus.call_finish(res); } catch (e) { console.warn(`virus-scan: no notification: ${e.message}`); }
            resolve();
        });
});

// Earlier finds stay listed while the file exists, unless this scan looked at it again.
const keepEarlier = (scan, earlier, seen) => {
    const covered = (p) => scan.state === 'done' && seen.some((f) => f === '/' || p === f || p.startsWith(`${f}/`));
    const listed = new Set(scan.finds.map((f) => f.path));
    const kept = (earlier?.finds || []).filter((f) => !listed.has(f.path) && !covered(f.path)
        && GLib.file_test(f.path, GLib.FileTest.EXISTS));
    scan.finds = [...scan.finds, ...kept].slice(0, Scan.MAX_FINDS);
};

async function run(scan, choice) {
    const missing = choice.folders.filter((f) => !GLib.file_test(f, GLib.FileTest.IS_DIR));
    choice.folders = choice.folders.filter((f) => !missing.includes(f));
    if (!choice.folders.length) throw new Error('The folder to scan is not there.');

    scan.engine = await serviceAnswers() ? 'service' : 'program';
    if (scan.engine === 'program' && !GLib.find_program_in_path('clamscan'))
        throw new Error('The scanner service does not answer, and the clamscan program is not installed.');

    scan.total = await countFiles(Scan.findArgs(choice));
    scan.oddNames = await countFiles(Scan.findArgs(choice, { odd: true }));
    if (cancelled) return;
    scan.state = 'scanning';

    let fatal = '';
    let scanner;
    if (scan.engine === 'service') {
        const find = spawn([...Scan.findArgs(choice), '-print0'], Gio.SubprocessFlags.STDERR_SILENCE);
        scanner = spawn(Scan.serviceArgs(), Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDERR_MERGE);
        exit(find);
        scanner.get_stdin_pipe().splice_async(find.get_stdout_pipe(),
            Gio.OutputStreamSpliceFlags.CLOSE_SOURCE | Gio.OutputStreamSpliceFlags.CLOSE_TARGET,
            GLib.PRIORITY_DEFAULT, null, (s, res) => {
                try { s.splice_finish(res); } catch (e) { if (!cancelled && !fatal) fatal = 'The list of files could not be read.'; }
            });
    } else {
        scanner = spawn(Scan.programArgs(choice), Gio.SubprocessFlags.STDERR_MERGE);
    }

    const lines = Scan.lineReader((line) => {
        const r = Scan.parseLine(line);
        if (!r) return;
        if (r.kind === 'fatal') {
            fatal ||= r.text;
            // Without its service every further call would fail the same way.
            if (scan.engine === 'service') scanner.force_exit();
            return;
        }
        scan.scanned += 1;
        if (r.kind === 'unreadable') scan.unreadable += 1;
        if (r.kind !== 'found') return;
        scan.found += 1;
        if (scan.finds.length < Scan.MAX_FINDS) scan.finds.push({ path: r.path, virus: r.virus });
    });
    await readAll(scanner.get_stdout_pipe(), (b) => lines.push(b.toArray()));
    lines.end();
    const status = await exit(scanner);
    if (cancelled) return;
    if (fatal) throw new Error(fatal);
    if (status >= 124 || (scan.total > 0 && scan.scanned === 0))
        throw new Error('The scanner stopped without an answer.');
    scan.state = 'done';
}

async function main() {
    // First, so that Stop right after the start is not missed.
    // GLib 2.80 moved this function. Older systems still have it in GLib.
    const onSignal = await import('gi://GLibUnix')
        .then((m) => m.default.signal_add).catch(() => GLib.unix_signal_add);
    onSignal(GLib.PRIORITY_HIGH, 15 /* SIGTERM */, () => {
        cancelled = true;
        for (const c of children) c.force_exit();
        return GLib.SOURCE_CONTINUE;
    });
    if (!ownName()) {
        print('virus-scan: another scan is running');
        return 0;
    }
    const choice = Scan.loadChoice();
    if (folders.length) Object.assign(choice, { folders, exclude: [] });
    choice.exclude = [...choice.exclude, Scan.QUARANTINE_DIR];
    const seen = [...choice.folders];

    const scan = {
        state: 'counting', scheduled, engine: 'program', started: Math.floor(Date.now() / 1000), finished: 0,
        total: 0, scanned: 0, unreadable: 0, oddNames: 0, found: 0, finds: [], error: '',
    };
    const save = () => Scan.writeJson(Scan.PROGRESS_PATH, scan);
    save();
    const ticker = GLib.timeout_add_seconds(GLib.PRIORITY_LOW, 1, () => {
        save();
        return GLib.SOURCE_CONTINUE;
    });

    try {
        await run(scan, choice);
        if (cancelled) scan.state = 'cancelled';
    } catch (e) {
        scan.state = cancelled ? 'cancelled' : 'failed';
        scan.error = cancelled ? '' : `${e.message}`.split('\n')[0];
    }
    GLib.source_remove(ticker);
    for (const c of children) c.force_exit();
    scan.finished = Math.floor(Date.now() / 1000);
    const { found } = scan;
    keepEarlier(scan, Scan.readScan(Scan.RESULT_PATH), seen);
    Scan.writeJson(Scan.RESULT_PATH, scan);
    GLib.unlink(Scan.PROGRESS_PATH);
    if (found > 0 && !cancelled) await notify(found);
    return scan.state === 'failed' ? 1 : 0;
}

// A main loop, because GJS uses a whole processor core while a top-level await waits.
let code = 1;
const loop = new GLib.MainLoop(null, false);
main().then((c) => { code = c; }, (e) => logError(e, 'virus-scan')).finally(() => loop.quit());
loop.run();
System.exit(code);
