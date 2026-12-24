// Runs the recorder's GStreamer pipeline when the recording has sound. run-recorder.sh
// starts it in place of gst-launch-1.0, which cannot do the two things sound needs:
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
//
//   gjs -m rec-pipeline.js <start-ns> <pipeline description>
//
// The description names its sound sources audio-desktop and audio-mic, the queue in
// front of the muxer audio-out and the video's depayloader video-in.
//
// Exit codes: 0 saved; 2 the sound could not start and nothing was read from stdin,
// so run-recorder.sh records without sound instead; 1 anything else. A sound source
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

// GStreamer's introspection data is a package of its own on some systems. Without it
// run-recorder.sh records without sound.
let Gst;
try {
    Gst = gi.require('Gst', '1.0');
} catch (e) {
    fail(2, e.message);
}

const [startArg, desc] = ARGV;
if (!/^[0-9]+$/.test(startArg ?? '') || !desc) fail(1, 'usage: rec-pipeline.js <start-ns> <pipeline>');
const startNs = BigInt(startArg);

Gst.init(null);
let pipeline;
try {
    pipeline = Gst.parse_launch(desc);
} catch (e) {
    fail(1, `bad pipeline: ${e.message}`);
}
const sources = SOUND_SOURCES.map((n) => pipeline.get_by_name(n)).filter(Boolean);
const videoPad = pipeline.get_by_name('video-in')?.get_static_pad('src') ?? null;
if (!sources.length || !pipeline.get_by_name('audio-out') || !videoPad) {
    fail(1, 'the pipeline lacks its named elements');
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
 * sent to it, and send_event would block this thread with it. A buffer the source
 * pushes after that is refused, and its task stops.
 */
function endSound() {
    if (soundEnded) return;
    soundEnded = true;
    for (const s of sources) s.get_static_pad('src').get_peer()?.send_event(Gst.Event.new_eos());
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

// The video's end of stream stays on the depayloader's output pad (it is a sticky
// event). Ten looks a second, only while recording; the sound then runs at most a
// tenth of a second past the last frame.
let eosWatch = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 100, () => {
    if (!videoPad.get_sticky_event(Gst.EventType.EOS, 0)) return GLib.SOURCE_CONTINUE;
    eosWatch = 0;
    endSound();
    return GLib.SOURCE_REMOVE;
});

// Reclaim temporary startup wrappers before settling into the recording loop.
System.gc();

loop.run();
if (eosWatch) GLib.source_remove(eosWatch);
bus.remove_signal_watch();
pipeline.set_state(Gst.State.NULL);
if (exitCode === 0 && soundLost) print(`sound-lost: ${soundLost}`);
System.exit(exitCode);
