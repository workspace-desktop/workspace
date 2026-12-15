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

/** Count normal files and names with a line break in one filesystem walk. */
const countFiles = async (args) => {
    let total = 0;
    let oddNames = 0;
    const child = spawn(args, Gio.SubprocessFlags.STDERR_SILENCE);
    await readAll(child.get_stdout_pipe(), (b) => {
        const arr = b.toArray();
        let odd = 0;
        for (let i = 0; i < arr.length; i++) if (arr[i] === 111 /* 'o' */) odd += 1;
        oddNames += odd;
        total += arr.length - odd;
    });
    return { total, oddNames, status: await exit(child) };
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

async function run(scan, choice, progress, earlier, unix) {
    choice.folders = choice.folders.filter((f) => {
        if (Scan.under(f, choice.exclude)) return false;
        if (GLib.file_test(f, GLib.FileTest.IS_DIR)) return true;
        scan.issues.push({ reason: 'missing', path: f });
        return false;
    });
    if (!choice.folders.length) throw new Error('No folders are available to scan.');

    scan.engine = await serviceAnswers() ? 'service' : 'program';
    if (cancelled) return;
    if (scan.engine === 'program' && !GLib.find_program_in_path('clamscan'))
        throw new Error('The scanner service does not answer, and the clamscan program is not installed.');

    const counts = await countFiles(Scan.countFindArgs(choice));
    if (counts.status && !cancelled) scan.issues.push({ reason: 'walk' });
    scan.total = counts.total;
    scan.oddNames = counts.oddNames;
    if (cancelled) return;
    scan.state = 'scanning';
    progress.now();

    let fatal = '';
    let scanner;
    let walk;
    if (scan.engine === 'service') {
        const find = spawn([...Scan.findArgs(choice), '-print0'], Gio.SubprocessFlags.STDERR_SILENCE);
        scanner = spawn(Scan.serviceArgs(), Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDERR_MERGE);
        walk = exit(find);
        // Keep reading answers while xargs waits for clamdscan to finish a batch.
        const input = scanner.get_stdin_pipe();
        unix.set_fd_nonblocking(input.get_fd(), true);
        input.splice_async(find.get_stdout_pipe(),
            Gio.OutputStreamSpliceFlags.CLOSE_SOURCE | Gio.OutputStreamSpliceFlags.CLOSE_TARGET,
            GLib.PRIORITY_DEFAULT, null, (s, res) => {
                try { s.splice_finish(res); } catch (e) { if (!cancelled && !fatal) fatal = 'The scanner stopped before it had the whole list of files.'; }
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
        // Only a clean answer about this file clears an earlier report.
        if (r.kind === 'clean' && earlier.has(r.path) && !Scan.uncertainName(r.path) && Scan.under(r.path, choice.folders)
            && !Scan.under(r.path, choice.exclude)) earlier.delete(r.path);
        scan.scanned += 1;
        if (r.kind === 'unreadable') scan.unreadable += 1;
        if (r.kind === 'found') {
            scan.found += 1;
            if (scan.finds.length < Scan.MAX_FINDS)
                scan.finds.push({ path: r.path, virus: r.virus, folder: Scan.folderOf(r.path), mount: Scan.mountOf(r.path) });
        }
        progress.soon();
    });
    await readAll(scanner.get_stdout_pipe(), (b) => lines.push(b.toArray()));
    lines.end();
    const status = await exit(scanner);
    const walkStatus = walk && await walk;
    if (cancelled) return;
    if (scan.engine === 'program' && (status > 2 || (status === 2 && !scan.scanned)))
        throw new Error(fatal || 'ClamAV stopped with an error. Some files may not have been checked.');
    if (fatal && (scan.engine === 'service' || !scan.scanned)) throw new Error(fatal);
    const unexplained = status === 2 && !scan.unreadable && !counts.status;
    // When the scanner dies, find fails too. That says nothing about the folders.
    if (walkStatus && !counts.status) scan.issues.push({ reason: 'walk' });
    if (fatal || unexplained) scan.issues.push({ reason: 'scanner' });
    else if (scan.scanned < scan.total) scan.issues.push({ reason: 'unanswered' });
    if (status >= 124 || (scan.total > 0 && scan.scanned === 0))
        throw new Error('The scanner stopped without an answer.');
    scan.state = 'done';
}

async function main() {
    // First, so that Stop right after the start is not missed.
    // Before GLib 2.80 the Unix functions were in GLib.
    const unix = await import('gi://GLibUnix').then((m) => m.default).catch(() => ({
        signal_add: GLib.unix_signal_add, set_fd_nonblocking: GLib.unix_set_fd_nonblocking,
    }));
    unix.signal_add(GLib.PRIORITY_HIGH, 15 /* SIGTERM */, () => {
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
    const previous = Scan.readScan(Scan.RESULT_PATH)?.finds || [];
    const earlier = new Set(previous.map((f) => f.path));

    const scan = {
        state: 'counting', scheduled, engine: 'program', started: Math.floor(Date.now() / 1000), finished: 0,
        total: 0, scanned: 0, unreadable: 0, oddNames: 0, found: 0, finds: [], issues: [], error: '',
    };
    const save = () => Scan.writeJson(Scan.PROGRESS_PATH, scan);
    // Write progress only when the scan actually moves, at most once a second, so an
    // idle wait on the scanner causes no timer wakeups or tmpfs rewrites.
    let flushTimer = 0;
    let dirty = false;
    const progress = {
        now() {
            dirty = false;
            if (flushTimer) {
                GLib.source_remove(flushTimer);
                flushTimer = 0;
            }
            save();
        },
        soon() {
            dirty = true;
            if (flushTimer) return;
            flushTimer = GLib.timeout_add_seconds(GLib.PRIORITY_LOW, 1, () => {
                flushTimer = 0;
                if (dirty) {
                    dirty = false;
                    save();
                }
                return GLib.SOURCE_REMOVE;
            });
        },
        stop() {
            dirty = false;
            if (flushTimer) GLib.source_remove(flushTimer);
            flushTimer = 0;
        },
    };
    progress.now();

    try {
        await run(scan, choice, progress, earlier, unix);
        if (cancelled) scan.state = 'cancelled';
    } catch (e) {
        scan.state = cancelled ? 'cancelled' : 'failed';
        scan.error = cancelled ? '' : `${e.message}`.split('\n')[0];
    }
    progress.stop();
    for (const c of children) c.force_exit();
    scan.finished = Math.floor(Date.now() / 1000);
    const { found } = scan;
    const listed = new Set(scan.finds.map((f) => f.path));
    const complete = scan.state === 'done' && !scan.issues.length && !scan.unreadable;
    const kept = previous.filter((f) => {
        if (listed.has(f.path)) return false;
        // The answers of this scan are about another disk.
        if (Scan.diskAway(f)) return true;
        if (Scan.uncertainName(f.path))
            return !complete || !Scan.under(f.path, choice.folders) || Scan.under(f.path, choice.exclude);
        return (scan.state !== 'done' || earlier.has(f.path)) && Scan.stillReported(f);
    });
    scan.finds = [...scan.finds, ...kept].slice(0, Scan.MAX_FINDS);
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
