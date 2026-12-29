// What a person tries out with a button on a question page: the sound, the microphone, the
// lock and the sleep. Unlike the checks these do something, and only after a click.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { CHECKS, SERVERS, blockersOf } from './checks.js';
import { ROOT, STATE, io, run, running } from './io.js';

/**
 * One try of a person. It is over when they leave the page or close the window: `stop()` ends
 * what runs for it. Whoever waits for something looks at `over` afterwards.
 */
export class Trial {
    over = false;
    ends = new Set();

    constructor() {
        running.add(this.stop);
    }

    stop = () => {
        if (this.over) return;
        this.over = true;
        running.delete(this.stop);
        for (const end of this.ends) end();
    };
}

/** Plays a short sound. False when nothing on this computer can. */
export async function playSound() {
    const player = ['pw-play', 'paplay'].find(io.has);
    return player !== undefined && (await run([player, `${ROOT}/workspace-theme/sounds/device-added.ogg`], 5000)).ok;
}

const RATE = 16000;
const SECOND = RATE * 2;
const PIPEWIRE = ['--raw', '--rate', `${RATE}`, '--channels', '1', '--format', 's16', '-'];
const PULSE = ['--raw', `--rate=${RATE}`, '--channels=1', '--format=s16le'];
const program = (pipewire, pulse) => (io.has(pipewire) ? [pipewire, ...PIPEWIRE] : io.has(pulse) ? [pulse, ...PULSE] : null);

/**
 * Records for some seconds into memory, never into a file. `onLevel` gets the loudness of
 * every tenth of a second, 0 to 1. Resolves to { sound, loudest }, with null for no sound.
 */
export const record = (seconds, onLevel, trial) => new Promise((resolve) => {
    const argv = program('pw-record', 'parecord');
    const parts = [];
    let size = 0;
    let loudest = 0;
    let proc = null;
    let timer = 0;
    let ended = false;
    const end = () => {
        if (ended) return;
        ended = true;
        if (timer) GLib.source_remove(timer);
        trial.ends.delete(end);
        proc?.force_exit();
        const sound = new Uint8Array(size);
        let at = 0;
        for (const p of parts) { sound.set(p, at); at += p.length; }
        resolve({ sound: size ? sound : null, loudest });
    };
    if (!argv) { end(); return; }
    try {
        proc = Gio.Subprocess.new(argv, Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE);
    } catch (e) { end(); return; }
    trial.ends.add(end);
    // A microphone that gives nothing must not hold the page.
    timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, seconds * 1000 + 2500, () => { timer = 0; end(); return GLib.SOURCE_REMOVE; });
    const next = () => proc.get_stdout_pipe().read_bytes_async(SECOND / 10, GLib.PRIORITY_DEFAULT, null, (pipe, res) => {
        if (ended) return;
        let bytes;
        try { bytes = pipe.read_bytes_finish(res).toArray(); } catch (e) { end(); return; }
        if (!bytes.length) { end(); return; }
        parts.push(bytes);
        size += bytes.length;
        const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.length);
        let level = 0;
        for (let i = 0; i + 1 < bytes.length; i += 2) level = Math.max(level, Math.abs(view.getInt16(i, true)) / 32768);
        loudest = Math.max(loudest, level);
        onLevel(level);
        if (size >= seconds * SECOND) end();
        else next();
    });
    next();
});

/** Plays what record() gave. */
export const playBack = (sound, trial) => new Promise((resolve) => {
    const argv = program('pw-play', 'paplay');
    let proc;
    try {
        proc = Gio.Subprocess.new(argv, Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDERR_SILENCE);
    } catch (e) { resolve(false); return; }
    const end = () => proc.force_exit();
    trial.ends.add(end);
    let timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, sound.length / SECOND * 1000 + 3000, () => { timer = 0; end(); return GLib.SOURCE_REMOVE; });
    proc.communicate_async(new GLib.Bytes(sound), null, (p, res) => {
        if (timer) GLib.source_remove(timer);
        trial.ends.delete(end);
        try { p.communicate_finish(res); resolve(p.get_successful()); } catch (e) { resolve(false); }
    });
});

const login = (path, iface, method, params = null) => new Promise((resolve) => {
    Gio.DBus.system.call('org.freedesktop.login1', path, `org.freedesktop.login1.${iface}`, method, params, null, Gio.DBusCallFlags.NONE, 10_000, null, (bus, res) => {
        try { bus.call_finish(res); resolve(true); } catch (e) { resolve(false); }
    });
});

/** Locks the screen, on every desktop that listens to the login service. */
export const lockScreen = () => login('/org/freedesktop/login1/session/auto', 'Session', 'Lock');

/** The computer sleeps this long. It has to be asleep before, or it does not wake up by itself. */
export const SLEEP_S = 40;
const ALARM = 'workspace-check-wake';
const MARK = `${STATE}/check-sleep.json`;
const NO_ALARM = ['systemctl', '--user', 'stop', `${ALARM}.timer`];
// Not with run(), which starts nothing more when the window has closed.
const noAlarm = () => { try { Gio.Subprocess.new(NO_ALARM, Gio.SubprocessFlags.STDERR_SILENCE); } catch (e) { /* no systemd */ } };
const bootId = () => io.read('/proc/sys/kernel/random/boot_id')?.trim();
// This clock goes on during sleep. The one of io.monotonic() stands still.
const uptime = () => Number(io.read('/proc/uptime')?.split(' ')[0]);
// How often the kernel slept since it started, or 0 where it does not say.
const sleeps = () => Number(io.read('/sys/power/suspend_stats/success') ?? 0);

const look = async () => {
    const data = async (id) => (await CHECKS.find((c) => c.id === id).run(io)).data ?? {};
    const [net, sound, screens] = await Promise.all([io.internet(Object.values(SERVERS)), data('sound'), data('screens')]);
    return { network: net.ipv6 || net.times.some((t) => t !== null) ? 1 : 0, sound: sound.outputs ?? 0, screens: screens.screens?.length ?? 0 };
};

/** Forget the last sleep test. */
export const forgetSleep = () => { GLib.unlink(MARK); };

/**
 * A sleep test that never ended, or null. The test leaves a note before the computer falls
 * asleep and takes it away when it is back. So a note that is still there tells of a
 * computer that did not wake up, or of a window that closed in between.
 */
export function lastSleep() {
    let note;
    try { note = JSON.parse(io.read(MARK)); } catch (e) { return null; }
    return note && { at: note.at, result: note.boot === bootId() ? 'closed' : 'no wake' };
}

let queue = Promise.resolve();

/**
 * Put the computer to sleep and look at what is back after it. A timer of systemd wakes it.
 * `tell` is called with "by hand" when the computer cannot do that, a few seconds before it
 * sleeps, and with "awake" when it is back. Null when the person left before it slept.
 */
export function sleepTest(tell, trial) {
    // One after the other: the end of a test takes its timer away, and that would be the one of the next.
    const test = queue.then(() => (trial.over ? null : sleepOnce(tell, trial)));
    queue = test.catch(() => {});
    return test;
}
async function sleepOnce(tell, trial) {
    const by = await blockersOf(io);
    if (trial.over) return null;
    if (by.length) return { result: 'held off', by, by_itself: null, seconds: null, lost: [] };
    const before = await look();
    if (trial.over) return null;
    const start = { up: uptime(), awake: io.monotonic(), sleeps: sleeps() };
    const awake = () => (io.monotonic() - start.awake) / 1e6;
    const asleep = () => uptime() - start.up - awake();
    // On some computers both clocks go on during a light sleep. The kernel counts that one too.
    const slept = () => asleep() >= 2 || sleeps() > start.sleeps;
    const set = uptime();
    trial.ends.add(noAlarm);
    await run(NO_ALARM, 3000);
    if (trial.over) return null;
    await run(['systemd-run', '--user', '--quiet', '--collect', `--unit=${ALARM}`, `--on-active=${SLEEP_S}s`,
        '--timer-property=WakeSystem=true', '--timer-property=AccuracySec=1s', 'true'], 5000);
    // Without the right to wake the computer the timer does not start.
    const alarm = (await run(['systemctl', '--user', 'is-active', `${ALARM}.timer`], 3000)).ok && io.list('/sys/class/rtc').length > 0;
    if (!alarm && !trial.over) {
        tell('by hand');
        await io.sleep(4000);
    }
    if (trial.over) {
        noAlarm(); // It can have started after the first time.
        return null;
    }
    GLib.mkdir_with_parents(STATE, 0o700);
    GLib.file_set_contents_full(MARK, JSON.stringify({ boot: bootId(), at: new Date().toISOString() }), GLib.FileSetContentsFlags.DURABLE, 0o600);
    let last = uptime();
    let gap = 0;
    const wait = async (ms) => {
        await io.sleep(ms);
        gap = Math.max(gap, uptime() - last);
        last = uptime();
    };
    // From here on it sleeps, so the timer stays, whoever leaves.
    trial.ends.delete(noAlarm);
    // The login service answers before the computer is asleep.
    const goes = await login('/org/freedesktop/login1', 'Manager', 'Suspend', new GLib.Variant('(b)', [false]));
    const limit = awake() + (goes ? SLEEP_S + 20 : 0);
    while (!slept() && awake() < limit) await wait(500);
    // Its count comes a moment after the first programs go on.
    if (!slept()) await wait(1000);
    const seconds = Math.round(Math.max(asleep(), gap));
    // Not every computer listens to the timer, and a person can be faster.
    const late = uptime() - set - SLEEP_S;
    // It is awake, whatever comes now.
    forgetSleep();
    await run(NO_ALARM, 3000);
    if (!slept()) {
        return { result: 'no sleep', by_itself: null, seconds: null, lost: [] };
    }
    tell('awake');
    // Wi-Fi needs a while.
    let lost;
    const until = awake() + 25;
    do {
        await io.sleep(1500);
        const now = await look();
        lost = Object.keys(before).filter((k) => now[k] < before[k]);
    } while (lost.length && awake() < until);
    return { result: 'woke', by_itself: alarm && late > -3 && late < 10, seconds, lost, back: Object.keys(before).filter((k) => before[k] && !lost.includes(k)) };
}
