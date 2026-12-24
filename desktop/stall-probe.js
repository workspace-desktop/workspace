#!/usr/bin/env -S gjs -m
//
// stall-probe — catch the "everything freezes for a second or two" hangs.
//
// Written for a specific report: shortly after login the desktop hitches for 1-2s every
// ~10s, then settles. Frame timing alone cannot explain that (the compositor renders at
// ~0.16ms/frame here), so the question is not "is drawing slow" but "WHO stopped
// answering, and what were they doing".
//
// Three independent clocks, because each one blames a different suspect:
//
//   1. TIMER LATENESS — a GLib timeout in THIS process. It measures how late our own
//      main loop is dispatched, which moves only if the machine as a whole is starved
//      (CPU contention, I/O storm, swap). Our loop does nothing, so if this is late the
//      cause is not any one program.
//
//   2. COMPOSITOR ROUNDTRIP — Gdk.Display.sync(), a real Wayland roundtrip. It returns
//      only after workspace-core has processed our request, so it measures the COMPOSITOR's
//      main loop directly. Late roundtrip + on-time timer = workspace-core blocked on
//      something (a synchronous D-Bus call, a device probe, a readback).
//
//   3. PER-PROCESS CPU — where the time actually went, sampled from /proc so a stalled
//      process is distinguishable from a spinning one. A component pinned at 100% is
//      busy; one at 0% while unresponsive is blocked on I/O or a D-Bus reply.
//
// Everything is appended as JSON Lines so a hang can be correlated after the fact
// against session.log and journalctl by timestamp.
//
// Usage:
//   gjs -m stall-probe.js [--seconds N] [--threshold MS] [--out PATH]
// Typically: start it right after logging in, let it run through the bad period.
//
// Run it on WAYLAND. Under GDK_BACKEND=x11 the roundtrip measures Xwayland, which sits
// between us and the compositor: a stalled Xwayland would then be reported as a stalled
// compositor, and a compositor stall shows up only once Xwayland notices. Native
// Wayland makes clock 2 a direct measurement of workspace-core's own main loop, which is the
// distinction the whole probe exists to make.
//
// It is a passive observer: no compositor state is touched, nothing is spawned, and the
// only side effect is the output file.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Gdk from 'gi://Gdk?version=4.0';
import Gtk from 'gi://Gtk?version=4.0';

const argv = ARGV;
const argOf = (name, dflt) => {
    const i = argv.indexOf(name);
    return i >= 0 && argv[i + 1] !== undefined ? argv[i + 1] : dflt;
};
const SECONDS = parseInt(argOf('--seconds', '300'), 10);
const THRESHOLD_MS = parseInt(argOf('--threshold', '250'), 10);
const OUT = argOf(
    '--out',
    GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'stall-probe.jsonl'])
);
/** Sampling period. Short enough that a 1s stall cannot fall between two ticks. */
const TICK_MS = 200;

Gtk.init();
const display = Gdk.Display.get_default();
if (!display) {
    printerr('stall-probe: no display. Run this inside the session you want to measure.');
    imports.system.exit(1);
}

// --- output ---------------------------------------------------------------------
GLib.mkdir_with_parents(GLib.path_get_dirname(OUT), 0o755);
const stream = Gio.File.new_for_path(OUT).append_to(Gio.FileCreateFlags.NONE, null);
const emit = (obj) => {
    try {
        stream.write_all(`${JSON.stringify(obj)}\n`, null);
        stream.flush(null);
    } catch (e) {
        printerr(`stall-probe: write failed: ${e}`);
    }
};
const stamp = () => GLib.DateTime.new_now_local().format('%Y-%m-%dT%H:%M:%S.%f').slice(0, 23);

// --- 3. per-process CPU, straight from /proc -------------------------------------
const CLK = 100; // USER_HZ; getconf CLK_TCK is 100 on every Linux we target
const readProcs = () => {
    const out = new Map();
    let dir;
    try {
        dir = Gio.File.new_for_path('/proc').enumerate_children(
            'standard::name', Gio.FileQueryInfoFlags.NONE, null);
    } catch (e) {
        return out;
    }
    let info;
    while ((info = dir.next_file(null)) !== null) {
        const pid = info.get_name();
        if (!/^\d+$/.test(pid)) continue;
        let cmd = '';
        try {
            const [ok, bytes] = GLib.file_get_contents(`/proc/${pid}/cmdline`);
            if (!ok) continue;
            cmd = new TextDecoder().decode(bytes).replace(/\0/g, ' ').trim();
        } catch (e) { continue; }
        if (!cmd) continue;
        // Only the shell's own processes: the compositor and its GJS components.
        let name = null;
        if (/workspace-core($|\s)/.test(cmd)) name = 'workspace-core';
        else if (/gjs .*\/(workspace-[a-z]+)\//.test(cmd)) name = cmd.match(/\/(workspace-[a-z]+)\//)[1];
        if (!name) continue;
        try {
            const [ok2, b2] = GLib.file_get_contents(`/proc/${pid}/stat`);
            if (!ok2) continue;
            // Split AFTER the comm field: a process name can contain spaces and ')'.
            const parts = new TextDecoder().decode(b2).split(') ').pop().split(' ');
            const ticks = parseInt(parts[11], 10) + parseInt(parts[12], 10); // utime+stime
            out.set(name, { pid: Number(pid), ticks });
        } catch (e) { /* exited mid-read */ }
    }
    return out;
};

/**
 * Read utime+stime for pids we already know, without walking /proc again.
 *
 * Enumerating /proc and reading every cmdline five times a second would make the probe
 * part of the problem it is measuring. The pid list only changes when a component
 * starts or dies, so it is refreshed on a slow cadence and the per-tick read is a
 * handful of /proc/<pid>/stat opens.
 */
const readTicks = (known) => {
    const out = new Map();
    for (const [name, info] of known) {
        try {
            const [ok, b] = GLib.file_get_contents(`/proc/${info.pid}/stat`);
            if (!ok) continue;
            const parts = new TextDecoder().decode(b).split(') ').pop().split(' ');
            out.set(name, { pid: info.pid, ticks: parseInt(parts[11], 10) + parseInt(parts[12], 10) });
        } catch (e) { /* exited since the last scan; the next rescan drops it */ }
    }
    return out;
};

// --- state ------------------------------------------------------------------------
/** Refresh the pid list this often (ticks). Components rarely come and go. */
const RESCAN_TICKS = 25;
let known = readProcs();
// Sampled EVERY tick, not only when a stall fires. Comparing against a snapshot taken
// at startup or at the previous stall averages the CPU over everything in between,
// which buries the short burst that caused this stall and can credit it to a process
// that was busy minutes ago.
let prevProcs = known;
let prevProcAt = GLib.get_monotonic_time();
let expected = GLib.get_monotonic_time() + TICK_MS * 1000;
/** How far the PREVIOUS tick ran past its interval; the next tick cannot start sooner. */
let selfOverrunMs = 0;
let ticks = 0;
let worstLate = 0;
let worstSync = 0;
let stalls = 0;
const started = GLib.get_monotonic_time();

emit({ t: stamp(), event: 'start', tick_ms: TICK_MS, threshold_ms: THRESHOLD_MS,
       seconds: SECONDS, note: 'late_ms = our own loop; sync_ms = the compositor' });
print(`stall-probe: writing ${OUT}`);
print(`stall-probe: ${SECONDS}s, flagging anything over ${THRESHOLD_MS}ms. Ctrl-C to stop early.`);

const loop = GLib.MainLoop.new(null, false);

GLib.timeout_add(GLib.PRIORITY_HIGH, TICK_MS, () => {
    const now = GLib.get_monotonic_time();
    // 1. how late were WE dispatched — discounting the part we caused ourselves.
    //
    // GLib schedules a repeating timeout from the START of its dispatch, so the next
    // firing is due at `now + TICK_MS` and `expected` follows that rule below. The one
    // way this probe distorts its own reading is by OVERRUNNING a tick: when the
    // Wayland roundtrip blocks for longer than TICK_MS, the deadline has already passed
    // by the time we return, GLib fires again immediately, and the overrun shows up as
    // system lateness — reporting a pure compositor stall as "both".
    //
    // Subtracting only the measured overrun fixes that without hiding anything.
    // Re-basing `expected` after the roundtrip instead — which is what this did for one
    // revision — pushes the deadline past GLib's actual next firing, so a REAL system
    // delay following a slow roundtrip gets clamped to zero and the compositor takes
    // the blame alone.
    const lateMs = Math.max(0, (now - expected) / 1000 - selfOverrunMs);

    // 2. how long the COMPOSITOR takes to answer a roundtrip
    const t0 = GLib.get_monotonic_time();
    try { display.sync(); } catch (e) { /* compositor gone; the exit check below fires */ }
    const syncMs = (GLib.get_monotonic_time() - t0) / 1000;

    // GLib's own rule: the next firing is due one interval after this dispatch began.
    expected = now + TICK_MS * 1000;

    ticks++;
    worstLate = Math.max(worstLate, lateMs);
    worstSync = Math.max(worstSync, syncMs);

    // 3. CPU since the PREVIOUS TICK, sampled every time so a stall is attributed to
    // the burst that caused it rather than to an average since the last one.
    if (ticks % RESCAN_TICKS === 0) known = readProcs();
    const procs = readTicks(known);
    const sampleAt = GLib.get_monotonic_time();

    if (lateMs >= THRESHOLD_MS || syncMs >= THRESHOLD_MS) {
        stalls++;
        const span = (sampleAt - prevProcAt) / 1e6;
        const cpu = {};
        for (const [name, cur] of procs) {
            const prev = prevProcs.get(name);
            if (!prev || prev.pid !== cur.pid) { cpu[name] = 'restarted'; continue; }
            cpu[name] = Number((((cur.ticks - prev.ticks) / CLK) / Math.max(span, 0.001) * 100).toFixed(1));
        }
        emit({
            t: stamp(),
            event: 'stall',
            late_ms: Number(lateMs.toFixed(1)),
            sync_ms: Number(syncMs.toFixed(1)),
            // The whole point of the probe: which clock moved.
            blame: syncMs >= THRESHOLD_MS && lateMs < THRESHOLD_MS ? 'compositor'
                 : lateMs >= THRESHOLD_MS && syncMs < THRESHOLD_MS ? 'system'
                 : 'both',
            cpu_pct: cpu,
        });
        printerr(`stall-probe: ${stamp()} late=${lateMs.toFixed(0)}ms sync=${syncMs.toFixed(0)}ms`);
    }
    prevProcs = procs;
    prevProcAt = sampleAt;
    // Measured at the very end, so it covers everything this callback does — the
    // roundtrip and the /proc reads alike.
    selfOverrunMs = Math.max(0, (GLib.get_monotonic_time() - now) / 1000 - TICK_MS);
    if ((now - started) / 1e6 >= SECONDS) { loop.quit(); return GLib.SOURCE_REMOVE; }
    return GLib.SOURCE_CONTINUE;
});

// Frame stats once a second: an fps collapse with a flat frame_ms means the compositor
// stopped being ASKED to draw (starved/blocked), not that drawing got expensive.
let diag = null;
try {
    diag = Gio.DBusProxy.new_for_bus_sync(
        Gio.BusType.SESSION, Gio.DBusProxyFlags.NONE, null,
        'org.workspacedesktop.Core', '/org/workspacedesktop/Diagnostics', 'org.workspacedesktop.Diagnostics1', null);
} catch (e) {
    printerr(`stall-probe: Diagnostics1 unavailable (${e.message}); continuing without frame stats`);
}
if (diag) {
    GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 1, () => {
        try {
            const json = diag.call_sync('GetStats', null, Gio.DBusCallFlags.NONE, 2000, null)
                .deep_unpack()[0];
            emit({ t: stamp(), event: 'frames', ...JSON.parse(json) });
        } catch (e) { /* a stalled compositor cannot answer; the roundtrip already logged it */ }
        return GLib.SOURCE_CONTINUE;
    });
}

loop.run();
emit({ t: stamp(), event: 'end', ticks, stalls,
       worst_late_ms: Number(worstLate.toFixed(1)), worst_sync_ms: Number(worstSync.toFixed(1)) });
print(`stall-probe: done. ${stalls} stall(s) in ${ticks} samples, ` +
      `worst late ${worstLate.toFixed(0)}ms, worst roundtrip ${worstSync.toFixed(0)}ms`);
print(`stall-probe: ${OUT}`);
