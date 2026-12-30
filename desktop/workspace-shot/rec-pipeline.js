// Runs the recorder's GStreamer pipeline when the recording has sound. run-recorder.sh
// starts it in place of gst-launch-1.0, which cannot do the three things sound needs:
//
// - One time line. The Core stamps each frame with the time since the recording
//   started (workspace-core/src/recording.rs). The sound sources stamp their buffers with
//   the pipeline clock minus the pipeline's base time. This process uses the
//   monotonic system clock, the one the Core reads, and sets the base time to the
//   Core's start (--start-ns) instead of letting the pipeline pick the moment it
//   started playing. Both then count from the same instant, so the sound lines up
//   with the picture however long GStreamer took to start.
// - An end. The frames end when the Core closes the pipe, but a sound source runs
//   until told to stop, and the muxer finishes the file only when every stream has
//   ended. Once the video has ended, the sound sources get end of stream too.
// - No sound from after the stop. Pictures may wait seconds for the encoder then, and
//   the video ends only after them. So the Core writes the time of the stop into a pipe
//   of its own (WORKSPACE_STOP_FD), also when the screen locks. The sound passes through
//   this process on its way to the encoder (passSound), one round after it was recorded,
//   and what is newer than the stop is thrown away.
//
//   gjs -m rec-pipeline.js <start-ns> <pipeline description>
//
// The description names its sound sources audio-desktop and audio-mic, the appsink and the
// appsrc between which the sound passes through here sound-out and sound-in, the queue
// in front of the muxer audio-out and the video's depayloader video-in.
//
// Exit codes: 0 saved; 2 something failed before anything was read from stdin, so
// run-recorder.sh records without sound instead; 1 anything else. A sound source
// that fails during the recording ends the sound there and the video goes on; the
// reason is printed as "sound-lost: <reason>" on stdout and the exit code stays 0.

import GLib from 'gi://GLib';
import System from 'system';
import gi from 'gi';

const SOUND_SOURCES = ['audio-desktop', 'audio-mic'];

function fail(code, why) {
    printerr(`rec-pipeline: ${why}`);
    System.exit(code);
}

// The introspection data can be missing: GStreamer's is a package of its own on some
// systems, and GLib before 2.80 has no GioUnix. An import at the top would end with 1, and
// one with await would leave loop.run() below inside a promise.
let Gst;
let UnixInputStream;
try {
    try {
        UnixInputStream = gi.require('GioUnix', '2.0').InputStream;
    } catch {
        UnixInputStream = gi.require('Gio', '2.0').UnixInputStream;
    }
    Gst = gi.require('Gst', '1.0');
} catch (e) {
    fail(2, e.message);
}

const [startArg, desc] = ARGV;
if (!/^[0-9]+$/.test(startArg ?? '') || !desc) fail(2, 'usage: rec-pipeline.js <start-ns> <pipeline>');
const startNs = BigInt(startArg);

Gst.init(null);
let pipeline;
try {
    pipeline = Gst.parse_launch(desc);
} catch (e) {
    fail(2, `bad pipeline: ${e.message}`);
}
const sources = SOUND_SOURCES.map((n) => pipeline.get_by_name(n)).filter(Boolean);
const videoPad = pipeline.get_by_name('video-in')?.get_static_pad('src') ?? null;
const [soundOut, soundIn] = ['sound-out', 'sound-in'].map((n) => pipeline.get_by_name(n));
if (!sources.length || !soundOut || !soundIn || !pipeline.get_by_name('audio-out') || !videoPad) {
    fail(2, 'the pipeline lacks its named elements');
}

// The Core's clock and start. GstSystemClock is CLOCK_MONOTONIC unless told otherwise.
const clock = Gst.SystemClock.obtain();
clock.clock_type = Gst.ClockType.MONOTONIC;
pipeline.use_clock(clock);
// No start time: the pipeline keeps the base time set here and gives it to every
// element on the way to PLAYING.
// GStreamer times are 64-bit: BigInt keeps them exact (GJS takes it for guint64).
pipeline.set_start_time(BigInt.asUintN(64, -1n)); // GST_CLOCK_TIME_NONE
pipeline.set_base_time(startNs);

const stopFd = parseInt(GLib.getenv('WORKSPACE_STOP_FD') ?? '', 10);
const stopPipe = stopFd >= 3 ? new UnixInputStream({ fd: stopFd, close_fd: true }) : null;
let stop = null;

/** When the recording stopped, in nanoseconds since its start, or null while it runs. */
function stopTime() {
    if (stop === null && stopPipe?.is_readable()) {
        const text = new TextDecoder().decode(stopPipe.read_bytes(32, null).toArray());
        // Without a time the Core went away: that is the end too, now.
        stop = /^[0-9]+\n$/.test(text) ? Number(text) : GLib.get_monotonic_time() * 1000 - Number(startNs);
    }
    return stop;
}

const loop = new GLib.MainLoop(null, false);
let exitCode = 0;
let soundEnded = false;
let soundLost = null;

/** The sound source a message comes from (an unplugged or vanished device), or null. */
function soundSourceOf(obj) {
    for (let o = obj; o; o = o.get_parent()) {
        if (sources.includes(o)) return o;
    }
    return null;
}

/**
 * End the sound: the muxer can then finish once the video has. The end of stream
 * goes into the pad after each source, not to the source itself: a live pulsesrc
 * that is waiting for data (a quiet or suspended microphone) never takes an event
 * sent to it, and send_event would block this thread with it.
 */
function endSound() {
    if (soundEnded) return;
    soundEnded = true;
    for (const s of sources) {
        // Close the device first, or the microphone counts as in use until the last
        // picture is written. And a source that only now gets to its first buffer would
        // begin the stream again after its end, and the file would never be finished.
        s.set_locked_state(true);
        s.set_state(Gst.State.NULL);
        s.get_static_pad('src').get_peer()?.send_event(Gst.Event.new_eos());
    }
}

// GJS has no working name for all of them.
const COPY = Gst.BufferCopyFlags.FLAGS | Gst.BufferCopyFlags.TIMESTAMPS | Gst.BufferCopyFlags.MEMORY;

/** The sound of the last round, which nobody has asked the Core about yet. */
let held = [];
let soundPassed = false;

/**
 * Hand the sound on to the encoder. All of `held` was recorded before this look at the
 * stop pipe, so while there is no stop it may pass. After one, the buffer it falls into
 * is cut there and the newer ones are dropped.
 */
function passSound() {
    const end = stopTime();
    if (end !== null) endSound();
    for (const buffer of held) {
        const [from, long] = [buffer.pts, buffer.duration];
        if (end === null || from + long <= end) {
            soundIn.emit('push-buffer', buffer);
        } else if (from < end) {
            // A sample is 4 or 8 bytes in the formats run-recorder.sh asks for.
            const size = Math.floor((buffer.get_size() * (end - from)) / long / 8) * 8;
            if (size > 0) soundIn.emit('push-buffer', buffer.copy_region(COPY, 0, size));
        }
    }
    held = [];
    // The last round had it all.
    if (soundOut.eos) {
        soundIn.emit('end-of-stream');
        soundPassed = true;
        return;
    }
    for (let sample; (sample = soundOut.emit('try-pull-sample', 0)); ) held.push(sample.get_buffer());
}

const bus = pipeline.get_bus();
bus.add_signal_watch();
// Detailed signals keep non-error/non-EOS bus chatter (state changes, tags, QoS)
// out of SpiderMonkey.
bus.connect('message::eos', () => {
    loop.quit();
});
bus.connect('message::error', (_bus, msg) => {
    const [err, debug] = msg.parse_error();
    const source = soundSourceOf(msg.src);
    // A device may complain while it is closed. The sound was over by then.
    if (source && soundEnded) return;
    if (source) {
        // That source stops here and the rest goes on: an end of stream in its
        // place closes its part of the sound (the whole track, or the mixer's
        // input for it) at what was recorded so far.
        soundLost ??= err.message;
        printerr(`rec-pipeline: sound lost: ${err.message} (${debug ?? ''})`);
        source.get_static_pad('src').get_peer()?.send_event(Gst.Event.new_eos());
        return;
    }
    printerr(`rec-pipeline: ${err.message} (${debug ?? ''})`);
    exitCode = 1;
    loop.quit();
});

// Stopped before the sound could begin: leave the devices alone.
if (stopTime() !== null) fail(2, 'the recording had ended');

// The sound devices open on the way to READY, before the file source reads anything:
// if that fails, run-recorder.sh can still record the same stream without sound.
if (pipeline.set_state(Gst.State.READY) === Gst.StateChangeReturn.FAILURE) {
    let why = 'the sound could not start';
    for (let m; (m = bus.pop_filtered(Gst.MessageType.ERROR));) why = m.parse_error()[0].message;
    pipeline.set_state(Gst.State.NULL);
    fail(2, why);
}
if (pipeline.set_state(Gst.State.PLAYING) === Gst.StateChangeReturn.FAILURE) {
    pipeline.set_state(Gst.State.NULL);
    fail(1, 'the pipeline would not start');
}

// Twenty rounds a second, only while recording. The video's end of stream stays on the
// depayloader's output pad (it is a sticky event).
let rounds = 0;
let round = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 50, () => {
    if (videoPad.get_sticky_event(Gst.EventType.EOS, 0)) endSound();
    passSound();
    // The buffers are bigger than their wrappers look to the garbage collector.
    if (++rounds % 200 === 0) System.gc();
    if (!soundPassed) return GLib.SOURCE_CONTINUE;
    round = 0;
    return GLib.SOURCE_REMOVE;
});

// Reclaim temporary startup wrappers before settling into the recording loop.
System.gc();

loop.run();
if (round) GLib.source_remove(round);
bus.remove_signal_watch();
pipeline.set_state(Gst.State.NULL);
if (exitCode === 0 && soundLost) print(`sound-lost: ${soundLost}`);
System.exit(exitCode);
