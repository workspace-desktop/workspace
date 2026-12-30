#!/usr/bin/env bash
# Runs desktop/workspace-shot/rec-pipeline.js for real, with test sources in place of the
# frames from the Core and of the sound server: one second of picture, and a sound
# source that never ends by itself. The recording has to end with the picture, and
# the file has to hold both, readable from start to end. Then a stop while pictures
# still come: the file has to hold them all, and the sound up to the stop.
#   bash desktop/workspace-shot/tests/rec-pipeline.test.sh
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*" >&2; cat "$TMP/log" >&2; exit 1; }

CAPS="audio/x-raw,format=S16LE,rate=48000,channels=1"
GATE="appsink name=sound-out sync=false async=false wait-on-eos=false appsrc name=sound-in format=time caps=$CAPS,layout=interleaved"
file="$TMP/one second.webm"
start_ns="$(gjs -c "print(imports.gi.GLib.get_monotonic_time() + '000')")"
: >"$TMP/log"
timeout 20 gjs -m "$HERE/../rec-pipeline.js" "$start_ns" "\
    videotestsrc is-live=true num-buffers=30 ! video/x-raw,width=160,height=120,framerate=30/1 \
        ! identity name=video-in ! videoconvert ! vp8enc deadline=1 ! queue ! mux. \
    audiotestsrc is-live=true name=audio-desktop ! audioconvert ! audioresample ! $CAPS ! $GATE ! opusenc \
        ! queue name=audio-out ! mux. \
    webmmux name=mux ! filesink location=\"$file\"" >"$TMP/log" 2>&1
rc=$?
[ "$rc" -eq 0 ] || fail "the recording ended with $rc (124: it did not end with the picture)"
[ -s "$file" ] || fail "no file"
timeout 20 gst-launch-1.0 -q filesrc location="$file" ! matroskademux name=in \
    in.video_0 ! queue ! vp8dec ! filesink location="$TMP/picture" \
    in.audio_0 ! queue ! opusdec ! audio/x-raw,format=S16LE ! filesink location="$TMP/sound" >"$TMP/log" 2>&1 ||
    fail "the file cannot be read back"
# 30 pictures of 160x120 in I420, and sound for about as long (at least half a second of
# 48 kHz, one channel).
[ "$(wc -c <"$TMP/picture")" -eq $((160 * 120 * 3 / 2 * 30)) ] || fail "not 30 pictures: $(wc -c <"$TMP/picture") bytes"
[ "$(wc -c <"$TMP/sound")" -ge 48000 ] || fail "too little sound: $(wc -c <"$TMP/sound") bytes"

# The Core stops a second after the start, and pictures come for another second.
file="$TMP/stopped.mkv"
start_ns="$(gjs -c "print(imports.gi.GLib.get_monotonic_time() + '000')")"
stop_ns=1000000000
timeout 20 gjs -c "imports.gi.GLib.usleep($((start_ns / 1000 + stop_ns / 1000)) - imports.gi.GLib.get_monotonic_time()); print($stop_ns)" |
    WORKSPACE_STOP_FD=3 timeout 20 gjs -m "$HERE/../rec-pipeline.js" "$start_ns" "\
    videotestsrc is-live=true num-buffers=60 ! video/x-raw,format=I420,width=160,height=120,framerate=30/1 \
        ! identity name=video-in ! queue ! mux. \
    audiotestsrc is-live=true samplesperbuffer=1920 name=audio-desktop ! $CAPS ! $GATE ! queue name=audio-out ! $CAPS ! mux. \
    matroskamux name=mux ! filesink location=\"$file\"" 3<&0 </dev/null >"$TMP/log" 2>&1
rc=$?
[ "$rc" -eq 0 ] || fail "the stopped recording ended with $rc"
LC_ALL=C timeout 20 gst-launch-1.0 -v filesrc location="$file" ! matroskademux name=in \
    in.video_0 ! queue ! filesink location="$TMP/picture" \
    in.audio_0 ! queue ! identity silent=false ! fakesink >"$TMP/log" 2>&1 || fail "the stopped file cannot be read back"
[ "$(wc -c <"$TMP/picture")" -eq $((160 * 120 * 3 / 2 * 60)) ] || fail "pictures got lost after the stop: $(wc -c <"$TMP/picture") bytes"
# The end of the last sound buffer in milliseconds: its time and its bytes, at 96 a ms.
# The source hands out 40 ms at a time, so without the piece before the stop it ends
# earlier. The file rounds to a millisecond.
end_ms="$(sed -n 's/.*chain .*(\([0-9]*\) bytes.*pts: 0:00:0\([0-9]\)\.\([0-9]\{3\}\).*/\1 \2\3/p' "$TMP/log" | tail -1 |
    { read -r bytes ms && echo $((10#$ms + bytes / 96)); })"
{ [ "${end_ms:-0}" -ge 998 ] && [ "$end_ms" -le 1000 ]; } || fail "the sound ends at ${end_ms:-?} ms, not at the stop"

# Every sound encoder that is here takes the sound the way run-recorder.sh passes it on.
gate="$(sed -n 's/^ *local gate="\(.*\)"$/\1/p' "$HERE/../run-recorder.sh")"
for enc in "fdkaacenc|S16LE" "avenc_aac|F32LE" "faac|S16LE" "opusenc|S16LE"; do
    IFS='|' read -r name format <<<"$enc"
    gst-inspect-1.0 --exists "$name" || continue
    caps="audio/x-raw,format=$format,rate=48000,channels=2"
    start_ns="$(gjs -c "print(imports.gi.GLib.get_monotonic_time() + '000')")"
    timeout 20 gjs -m "$HERE/../rec-pipeline.js" "$start_ns" "\
        videotestsrc is-live=true num-buffers=15 ! video/x-raw,framerate=30/1 ! identity name=video-in ! fakesink \
        audiotestsrc is-live=true name=audio-desktop ! audioconvert ! audioresample ! $caps ! ${gate//\$caps/$caps} \
            ! $name ! queue name=audio-out ! filesink location=\"$TMP/$name\"" >"$TMP/log" 2>&1 || fail "$name ended with $?"
    [ -s "$TMP/$name" ] || fail "$name wrote nothing"
done

# A stop from before the sound started: the frames are left for a recording without it.
left="$(echo frames | { echo 5 | { WORKSPACE_STOP_FD=3 timeout 20 gjs -m "$HERE/../rec-pipeline.js" 1 "\
    fdsrc fd=0 ! identity name=video-in ! fakesink audiotestsrc name=audio-desktop ! $GATE ! queue name=audio-out ! fakesink" \
    3<&0 <&4 2>"$TMP/log"; echo "$?"; } 4<&0; cat; })"
[ "$left" = "2
frames" ] || fail "stopped before the start: $left"

# A stop as soon as the first picture is written: hardly any sound, and it ends all the same.
start_ns="$(gjs -c "print(imports.gi.GLib.get_monotonic_time() + '000')")"
timeout 20 gjs -c "const { Gio, GLib } = imports.gi;
    while (!Gio.File.new_for_path(ARGV[0]).query_exists(null)) GLib.usleep(1000);
    print(GLib.get_monotonic_time() * 1000 - $start_ns)" "$TMP/begun" |
    WORKSPACE_STOP_FD=3 timeout 20 gjs -m "$HERE/../rec-pipeline.js" "$start_ns" "\
    videotestsrc is-live=true num-buffers=15 ! video/x-raw,width=160,height=120,framerate=30/1 \
        ! identity name=video-in ! filesink location=\"$TMP/begun\" \
    audiotestsrc is-live=true name=audio-desktop ! $CAPS ! $GATE ! queue name=audio-out ! fakesink" \
    3<&0 </dev/null >"$TMP/log" 2>&1 || fail "stopped at once: exit $?"

# Without introspection data for GStreamer or GioUnix (here files that are none) it leaves
# the frames alone and exits with 2, and run-recorder.sh records them without sound.
for lib in Gst-1.0 GioUnix-2.0; do
    mkdir "$TMP/$lib"
    echo none >"$TMP/$lib/$lib.typelib"
    left="$(echo frames | { GI_TYPELIB_PATH="$TMP/$lib" timeout 20 gjs -m "$HERE/../rec-pipeline.js" 1 x 2>"$TMP/log"; echo "$?"; cat; })"
    [ "$left" = "2
frames" ] || fail "without $lib: $left"
done
echo "rec-pipeline.js: all checks passed"
