#!/usr/bin/env bash
# Runs desktop/workspace-shot/rec-pipeline.js for real, with test sources in place of the
# frames from the Core and of the sound server: one second of picture, and a sound
# source that never ends by itself. The recording has to end with the picture, and
# the file has to hold both, readable from start to end.
#   bash desktop/workspace-shot/tests/rec-pipeline.test.sh
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*" >&2; cat "$TMP/log" >&2; exit 1; }

file="$TMP/one second.webm"
start_ns="$(gjs -c "print(imports.gi.GLib.get_monotonic_time() + '000')")"
: >"$TMP/log"
timeout 20 gjs -m "$HERE/../rec-pipeline.js" "$start_ns" "\
    videotestsrc is-live=true num-buffers=30 ! video/x-raw,width=160,height=120,framerate=30/1 \
        ! identity name=video-in ! videoconvert ! vp8enc deadline=1 ! queue ! mux. \
    audiotestsrc is-live=true name=audio-desktop ! audioconvert ! audioresample ! opusenc \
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

# Without GStreamer's introspection data (here a file that is none) it leaves the frames
# alone and exits with 2, and run-recorder.sh records them without sound.
mkdir "$TMP/typelibs"
echo none >"$TMP/typelibs/Gst-1.0.typelib"
left="$(echo frames | { GI_TYPELIB_PATH="$TMP/typelibs" timeout 20 gjs -m "$HERE/../rec-pipeline.js" 1 x 2>"$TMP/log"; echo "$?"; cat; })"
[ "$left" = "2
frames" ] || fail "without the introspection data: $left"
echo "rec-pipeline.js: all checks passed"
