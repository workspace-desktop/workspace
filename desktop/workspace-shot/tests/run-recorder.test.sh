#!/usr/bin/env bash
# Tests the GStreamer pipeline desktop/workspace-shot/run-recorder.sh starts: the fixed glibc
# mmap threshold (tunables already set are kept in front of it, a threshold already
# set is left alone), the pipeline each encoder gets, the sound check
# (--probe-audio) and the pipeline for each sound choice, with the fallbacks when a
# device or the sound server is missing. PATH holds fake gst, gjs and pactl tools,
# so nothing is encoded, no device opens and no notification goes out.
#   bash desktop/workspace-shot/tests/run-recorder.test.sh
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
SCRIPT="$HERE/../run-recorder.sh"

TMP="$(mktemp -d)"
# In a file: many checks run in a subshell.
fail() { echo "FAIL: $*" >&2; echo x >>"$TMP/fails"; }
trap 'rm -rf "$TMP"' EXIT

BASH_BIN="$(command -v bash)"
mkdir -p "$TMP/bin" "$TMP/home" "$TMP/tmp"
for tool in cat date dirname ln mkdir mktemp mv rm rmdir sed timeout sh; do
    ln -s "$(command -v "$tool")" "$TMP/bin/$tool"
done
# Every element is there.
# Every element is there but those named in $MISSING.
cat >"$TMP/bin/gst-inspect-1.0" <<'FAKE'
#!/bin/sh
for a in "$@"; do case " ${MISSING:-} " in *" $a "*) exit 1 ;; esac; done
# The sizes the graphics card's encoder takes, then its rate control modes.
case "$*" in *--exists*) ;; *vah264enc)
    echo "  SINK template: 'sink'"
    echo "                  width: [ 128, 4096 ] (GstIntRange)"
    echo "                 height: [ 128, 4096 ] (GstIntRange)"
    echo "  SRC template: 'src'"
    echo "                  width: [ 1, 4096 ] (GstIntRange)"
    echo "                 height: [ 1, 4096 ] (GstIntRange)"
    for m in ${MODES-cbr vbr cqp qvbr}; do echo "      (2): $m    - A mode"; done ;;
esac
exit 0
FAKE
# The encoder check (videotestsrc) passes; the real run writes down its tunables and
# pipeline, reads the stream and writes a file where filesink would.
cat >"$TMP/bin/gst-launch-1.0" <<'FAKE'
#!/bin/sh
case "$*" in *videotestsrc*)
    [ -n "${FORBID_WORKS:-}" ] && exit 99
    exit 0
    ;;
esac
echo "GLIBC_TUNABLES=${GLIBC_TUNABLES-unset}" >"$LOG"
echo "$*" >>"$LOG"
cat >/dev/null
# $GST_SAYS: what a failing pipeline prints before it exits with $GST_RC.
[ -z "${GST_SAYS:-}" ] || { echo "$GST_SAYS" >&2; exit "${GST_RC:-1}"; }
for a in "$@"; do case "$a" in location=*) echo video >"$(printf "%s\n" "${a#location=}" | sed 's/^"//; s/"$//; s/\\\(.\)/\1/g')" ;; esac; done
exit 0
FAKE
chmod +x "$TMP/bin/gst-inspect-1.0" "$TMP/bin/gst-launch-1.0"
# rec-pipeline.js: writes down its arguments, writes the file and exits $GJS_RC,
# printing $GJS_OUT.
cat >"$TMP/bin/gjs" <<'FAKE'
#!/bin/sh
case "$2" in */remember.js) echo "$3" >"$LOG.recent"; exit 0 ;; esac
echo "GJS_DISABLE_JIT=${GJS_DISABLE_JIT-unset} ${0##*/} $*" >"$LOG"
cat >/dev/null
# $4 is the description; its location is quoted, with \\ and \" escaped.
f="$(printf '%s' "$4" | sed -e 's/.*location="//' -e 's/"$//' -e 's/\\"/"/g' -e 's/\\\\/\\/g')"
[ "${GJS_RC:-0}" = 2 ] || echo video >"$f"
[ -n "${GJS_OUT:-}" ] && echo "$GJS_OUT"
exit "${GJS_RC:-0}"
FAKE
# The sound server: $PACTL is ok (an output and a microphone), nomic (the default
# source is the output's monitor), nosink or down.
cat >"$TMP/bin/pactl" <<'FAKE'
#!/bin/sh
case "${PACTL:-ok}" in down) exit 1 ;; esac
echo "Server Name: PulseAudio (on PipeWire 1.6.10)"
case "${PACTL:-ok}" in nosink) echo "Default Sink: auto_null" ;; *) echo "Default Sink: alsa_output.usb" ;; esac
case "${PACTL:-ok}" in nomic) echo "Default Source: alsa_output.usb.monitor" ;; *) echo "Default Source: alsa_input.pci" ;; esac
FAKE
printf '#!/bin/sh\necho "$HOME/Videos"\n' >"$TMP/bin/xdg-user-dir"
printf '#!/bin/sh\necho "$*" >"$NOTIFY"\n' >"$TMP/bin/gdbus"
chmod +x "$TMP/bin/xdg-user-dir" "$TMP/bin/gdbus" "$TMP/bin/gjs" "$TMP/bin/pactl"

run() { # [env assignments...] [-- recorder arguments...]: the fake gst tool's log
    local envs=()
    while [ $# -gt 0 ] && [ "$1" != "--" ]; do envs+=("$1"); shift; done
    [ $# -gt 0 ] && shift
    : >"$TMP/log"
    : >"$TMP/log.recent"
    : >"$TMP/notify"
    env -i PATH="$TMP/bin" HOME="$TMP/home" TMPDIR="$TMP/tmp" LOG="$TMP/log" NOTIFY="$TMP/notify" "${envs[@]}" \
        "$BASH_BIN" "$SCRIPT" "$@" </dev/null 2>"$TMP/stderr" || fail "the recorder failed: $(cat "$TMP/stderr")"
    cat "$TMP/log"
}

T=glibc.malloc.mmap_threshold=33554432
R=glibc.malloc.trim_threshold=268435456:glibc.malloc.arena_max=1
Q="identity drop-allocation=true ! queue max-size-buffers=4 max-size-bytes=0 max-size-time=0"
got="$(run)"
first="$(echo "$got" | head -1)"
pipeline="$(echo "$got" | tail -1)"
[ "$first" = "GLIBC_TUNABLES=$T:$R" ] || fail "the threshold was not set: $first"
case "$pipeline" in
    *"gdpdepay ! $Q ! vah264enc ref-frames=1 target-usage=3 rate-control=cqp qpi=16 qpp=18 ! h264parse ! mp4mux !"*) ;;
    *) fail "VA-API's pipeline is not as expected: $pipeline" ;;
esac
ls "$TMP/home/Videos/Screencasts/"*.mp4 >/dev/null 2>&1 || fail "no video was written"

# The best mode the driver has, asked for whether or not the encoder was probed before.
quality() { # modes, wanted settings
    local got
    for args in "" "--encoder vah264enc"; do
        # shellcheck disable=SC2086 # two arguments or none
        got="$(run MODES="$1" -- $args | tail -1)"
        case "$got" in *"$Q ! vah264enc$2 ! h264parse"*) ;; *) fail "VA-API with the modes '$1' $args: $got" ;; esac
    done
}
quality "cbr icq" " ref-frames=1 target-usage=3 rate-control=icq qpi=18"
quality "cbr vbr qvbr" " ref-frames=1 target-usage=3 rate-control=qvbr qpi=18"
quality "cbr vbr" " ref-frames=1 target-usage=3"
quality "" " ref-frames=1 target-usage=3"

got="$(run GLIBC_TUNABLES=glibc.malloc.tcache_count=0 | head -1)"
[ "$got" = "GLIBC_TUNABLES=glibc.malloc.tcache_count=0:$T:$R" ] \
    || fail "tunables already set were not kept in front ($got)"
got="$(run GLIBC_TUNABLES=glibc.malloc.mmap_threshold=65536 | head -1)"
[ "$got" = "GLIBC_TUNABLES=glibc.malloc.mmap_threshold=65536:$R" ] \
    || fail "a threshold already set was replaced ($got)"

# Other encoders. x264 takes the frames as they are, the rest want them converted.
pipeline="$(run WORKSPACE_RECORDER_ENCODER=x264enc | tail -1)"
case "$pipeline" in
    *"gdpdepay ! $Q ! x264enc "*" pass=qual quantizer=20 bitrate=50000 ! h264parse ! mp4mux !"*) ;;
    *) fail "x264's pipeline is not as expected: $pipeline" ;;
esac
pipeline="$(run WORKSPACE_RECORDER_ENCODER=vp9enc | tail -1)"
case "$pipeline" in
    *"gdpdepay ! $Q ! videoconvert n-threads=2 ! video/x-raw,format=I420 ! vp9enc"*"! webmmux !"*) ;;
    *) fail "vp9's pipeline is not as expected: $pipeline" ;;
esac

# --- Sound -----------------------------------------------------------------------

probe() { # [env assignments...]: the sound check's output
    env -i PATH="$TMP/bin" HOME="$TMP/home" "$@" "$BASH_BIN" "$SCRIPT" --probe-audio 2>/dev/null
}
got="$(probe)"
[ "$got" = "$(printf 'desktop ok\ndesktop+mic ok')" ] || fail "the check with both devices: $got"
got="$(probe PACTL=nomic)"
[ "$got" = "$(printf 'desktop ok\ndesktop+mic no no microphone')" ] || fail "the check without a microphone: $got"
got="$(probe PACTL=nosink)"
[ "$got" = "$(printf 'desktop no no sound output\ndesktop+mic no no sound output')" ] \
    || fail "the check without an output: $got"
got="$(probe PACTL=down)"
[ "$got" = "$(printf 'desktop no no sound server is running\ndesktop+mic no no sound server is running')" ] \
    || fail "the check without a sound server: $got"
got="$(probe MISSING=pulsesrc)"
case "$got" in "desktop no the GStreamer PulseAudio plugin"*) ;; *) fail "the check without pulsesrc: $got" ;; esac
rm "$TMP/bin/pactl.off" 2>/dev/null; mv "$TMP/bin/pactl" "$TMP/bin/pactl.off"
got="$(probe)"
case "$got" in "desktop no pactl is not installed"*) ;; *) fail "the check without pactl: $got" ;; esac
mv "$TMP/bin/pactl.off" "$TMP/bin/pactl"

# Desktop audio: rec-pipeline.js gets the Core's start and the pipeline, with the
# output's monitor and no microphone, encoded to AAC into the same MP4.
got="$(run WORKSPACE_RECORDER_ENCODER=x264enc -- --audio desktop --start-ns 123456789)"
case "$got" in "GJS_DISABLE_JIT=1 workspace-rec -m "*"/rec-pipeline.js 123456789 "*) ;; *) fail "desktop audio did not go to rec-pipeline.js under another name and with GJS_DISABLE_JIT=1: $got" ;; esac
ls -d "$TMP/tmp/"workspace-recorder-* >/dev/null 2>&1 && fail "the link to gjs is still there"
case "$got" in
    *"gdpdepay name=video-in ! $Q ! x264enc"*"! queue max-size-buffers=0 max-size-bytes=8388608 max-size-time=1500000000 ! mux."*) ;;
    *) fail "desktop audio's video part: $got" ;;
esac
case "$got" in
    *"pulsesrc client-name=workspace-recorder provide-clock=false name=audio-desktop device=@DEFAULT_MONITOR@ ! audioconvert ! audioresample ! audio/x-raw,format=S16LE,rate=48000,channels=2 ! appsink name=sound-out sync=false async=false wait-on-eos=false appsrc name=sound-in format=time caps=audio/x-raw,format=S16LE,rate=48000,channels=2,channel-mask=(bitmask)0x3,layout=interleaved ! fdkaacenc bitrate=160000 ! aacparse ! queue name=audio-out max-size-buffers=0 max-size-bytes=33554432 max-size-time=0 ! mux. mp4mux name=mux ! filesink location=\""*".mp4.part\""*) ;;
    *) fail "desktop audio's sound part: $got" ;;
esac
case "$got" in *audio-mic* | *audiomixer*) fail "desktop audio opened the microphone: $got" ;; esac
ls "$TMP/home/Videos/Screencasts/"*.mp4 >/dev/null 2>&1 || fail "no video with sound was written"
grep -q "Saved to" "$TMP/notify" || fail "no saved notice: $(cat "$TMP/notify")"
[ -s "$(cat "$TMP/log.recent")" ] || fail "the recording is not among the recent files: $(cat "$TMP/log.recent")"

# Desktop audio and microphone: both sources into audiomixer, one track.
got="$(run WORKSPACE_RECORDER_ENCODER=x264enc -- --audio desktop+mic --start-ns 5)"
case "$got" in
    *"name=audio-desktop device=@DEFAULT_MONITOR@ ! "*"! queue max-size-buffers=0 max-size-bytes=0 max-size-time=200000000 ! mix. pulsesrc client-name=workspace-recorder provide-clock=false name=audio-mic ! "*"! queue max-size-buffers=0 max-size-bytes=0 max-size-time=200000000 ! mix. audiomixer name=mix start-time-selection=first"*"! audio/x-raw,format=S16LE,rate=48000,channels=2 ! appsink name=sound-out sync=false async=false wait-on-eos=false appsrc name=sound-in format=time caps=audio/x-raw,format=S16LE,rate=48000,channels=2,channel-mask=(bitmask)0x3,layout=interleaved ! fdkaacenc"*"name=audio-out"*) ;;
    *) fail "desktop audio and microphone: $got" ;;
esac

# avenc_aac gets F32LE directly without a second audioconvert.
got="$(run MISSING="fdkaacenc" WORKSPACE_RECORDER_ENCODER=x264enc -- --audio desktop --start-ns 5)"
case "$got" in
    *"appsrc name=sound-in format=time caps=audio/x-raw,format=F32LE,rate=48000,channels=2,channel-mask=(bitmask)0x3,layout=interleaved ! avenc_aac bitrate=160000 ! aacparse !"*) ;;
    *) fail "avenc_aac did not get F32LE directly: $got" ;;
esac

# The microphone gone since the tool checked: desktop audio only, and the notice says so.
got="$(run PACTL=nomic WORKSPACE_RECORDER_ENCODER=x264enc -- --audio desktop+mic --start-ns 5)"
case "$got" in *audio-desktop*) ;; *) fail "without a microphone the desktop sound went too: $got" ;; esac
case "$got" in *audio-mic*) fail "a missing microphone was still asked for: $got" ;; esac
grep -q "Recorded without the microphone: no microphone." "$TMP/notify" || fail "no microphone notice: $(cat "$TMP/notify")"

# No sound server: the plain gst-launch pipeline, and the notice says why.
got="$(run PACTL=down WORKSPACE_RECORDER_ENCODER=x264enc -- --audio desktop --start-ns 5)"
case "$got" in *"gdpdepay ! $Q ! x264enc"*"! mp4mux ! filesink"*) ;; *) fail "no server should record without sound: $got" ;; esac
case "$got" in *" -m "* | *pulsesrc*) fail "no server still tried sound: $got" ;; esac
grep -q "Recorded without sound: no sound server is running." "$TMP/notify" || fail "no server notice: $(cat "$TMP/notify")"

# The sound could not start (rec-pipeline.js exit 2): recorded again without it.
got="$(run GJS_RC=2 WORKSPACE_RECORDER_ENCODER=x264enc -- --audio desktop --start-ns 5)"
case "$got" in *"gdpdepay ! $Q ! "*"! mp4mux ! filesink"*) ;; *) fail "a sound that would not start did not fall back: $got" ;; esac
grep -q "Recorded without sound: it could not start." "$TMP/notify" || fail "no fallback notice: $(cat "$TMP/notify")"

# The same when gjs does not start at all, as with a script interpreter that is not there.
mv "$TMP/bin/gjs" "$TMP/bin/gjs.off"
printf '#!/nonexistent\n' >"$TMP/bin/gjs"
chmod +x "$TMP/bin/gjs"
got="$(run WORKSPACE_RECORDER_ENCODER=x264enc -- --audio desktop --start-ns 5)"
case "$got" in *"gdpdepay ! $Q ! "*"! mp4mux ! filesink"*) ;; *) fail "without gjs nothing was recorded: $got" ;; esac
grep -q "Recorded without sound: it could not start." "$TMP/notify" || fail "no notice without gjs: $(cat "$TMP/notify")"
mv "$TMP/bin/gjs.off" "$TMP/bin/gjs"

# The sound stopped part way: the file is kept and the notice says so.
run GJS_OUT="sound-lost: device unplugged" WORKSPACE_RECORDER_ENCODER=x264enc -- --audio desktop --start-ns 5 >/dev/null
grep -q "The sound stopped early: device unplugged." "$TMP/notify" || fail "no early stop notice: $(cat "$TMP/notify")"

# No start time, or an unknown choice: no sound rather than sound out of step.
got="$(run WORKSPACE_RECORDER_ENCODER=x264enc -- --audio desktop)"
case "$got" in *" -m "*) fail "sound without a start time: $got" ;; esac
got="$(run WORKSPACE_RECORDER_ENCODER=x264enc -- --audio mic --start-ns 5)"
case "$got" in *" -m "* | *pulsesrc*) fail "an unknown choice recorded sound: $got" ;; esac
got="$(run WORKSPACE_RECORDER_ENCODER=x264enc -- --audio desktop --start-ns 12x)"
case "$got" in *" -m "*) fail "a bad start time was used: $got" ;; esac

# WebM gets Opus; MP4 without an AAC encoder takes Opus too.
got="$(run WORKSPACE_RECORDER_ENCODER=vp9enc -- --audio desktop --start-ns 5)"
case "$got" in *"! opusenc bitrate=128000 ! queue name=audio-out"*"webmmux name=mux"*) ;; *) fail "WebM's sound: $got" ;; esac
got="$(run MISSING="fdkaacenc avenc_aac faac" WORKSPACE_RECORDER_ENCODER=x264enc -- --audio desktop --start-ns 5)"
case "$got" in *"! opusenc bitrate=128000 !"*"mp4mux name=mux"*) ;; *) fail "MP4 without AAC: $got" ;; esac

# A folder with a space and a quote stays one location in the description.
mkdir -p "$TMP/my \"home\""
got="$(run HOME="$TMP/my \"home\"" WORKSPACE_RECORDER_ENCODER=x264enc -- --audio desktop --start-ns 5)"
case "$got" in *"location=\"$TMP/my \\\"home\\\"/Videos/Screencasts/"*) ;; *) fail "the location is not quoted: $got" ;; esac
got="$(run HOME="$TMP/my \"home\"" WORKSPACE_RECORDER_ENCODER=x264enc -- --start-ns 5)"
case "$got" in *"location=\"$TMP/my \\\"home\\\"/Videos/Screencasts/"*) ;; *) fail "the location without sound is not quoted: $got" ;; esac

# The element-list cache calls gst-inspect-1.0 once across all audio checks and
# still reports missing elements.
mkdir -p "$TMP/cache-bin"
for tool in "$TMP/bin/"*; do ln -s "$tool" "$TMP/cache-bin/$(basename "$tool")"; done
rm "$TMP/cache-bin/gst-inspect-1.0"
cat >"$TMP/cache-bin/gst-inspect-1.0" <<'FAKE'
#!/bin/sh
echo x >>"$INSPECT_COUNT"
if [ "${1:-}" = "--sort=none" ]; then
    for elem in gdpdepay videoconvert x264enc mp4mux h264parse pulsesrc audiomixer audioconvert audioresample appsink appsrc fdkaacenc aacparse opusenc; do
        case " ${MISSING:-} " in *" $elem "*) continue ;; esac
        printf 'plug:  %s: desc\n' "$elem"
    done
    exit 0
fi
for a in "$@"; do case " ${MISSING:-} " in *" $a "*) exit 1 ;; esac; done
exit 0
FAKE
chmod +x "$TMP/cache-bin/gst-inspect-1.0"
: >"$TMP/inspect-count"
got="$(env -i PATH="$TMP/cache-bin" HOME="$TMP/home" INSPECT_COUNT="$TMP/inspect-count" "$BASH_BIN" "$SCRIPT" --probe-audio 2>/dev/null)"
[ "$got" = "$(printf 'desktop ok\ndesktop+mic ok')" ] || fail "cached probe-audio failed: $got"
count="$(wc -l <"$TMP/inspect-count" | tr -d ' ')"
[ "$count" -eq 1 ] || fail "cached probe-audio called gst-inspect-1.0 $count times, expected 1"
: >"$TMP/inspect-count"
got="$(env -i PATH="$TMP/cache-bin" HOME="$TMP/home" INSPECT_COUNT="$TMP/inspect-count" MISSING="pulsesrc" "$BASH_BIN" "$SCRIPT" --probe-audio 2>/dev/null)"
case "$got" in "desktop no the GStreamer PulseAudio plugin"*) ;; *) fail "cached probe-audio missed missing pulsesrc: $got" ;; esac
count="$(wc -l <"$TMP/inspect-count" | tr -d ' ')"
[ "$count" -eq 1 ] || fail "cached missing-element check called gst-inspect-1.0 $count times, expected 1"

# Reusing a probed encoder skips the videotestsrc test encode, while an explicit
# WORKSPACE_RECORDER_ENCODER override or a missing element falls back to probing.
got="$(run FORBID_WORKS=1 -- --encoder vah264enc --audio desktop --start-ns 5)"
case "$got" in *"! vah264enc ref-frames=1 target-usage=3 rate-control=cqp qpi=16 qpp=18 ! h264parse"*) ;; *) fail "--encoder vah264enc did not skip works(): $got" ;; esac
got="$(run WORKSPACE_RECORDER_ENCODER=vp9enc -- --encoder vah264enc --audio desktop --start-ns 5)"
case "$got" in *"! vp9enc "* ) ;; *) fail "WORKSPACE_RECORDER_ENCODER did not override --encoder: $got" ;; esac
got="$(run MISSING=vah264enc -- --encoder vah264enc --audio desktop --start-ns 5)"
case "$got" in *"! x264enc "* ) ;; *) fail "missing probed encoder did not fall back: $got" ;; esac
got="$(run -- --encoder bogus --audio desktop --start-ns 5)"
case "$got" in *"! vah264enc "* ) ;; *) fail "bad --encoder did not fall back to pick: $got" ;; esac

# --- Sizes -----------------------------------------------------------------------

# An area of 471 x 86, which the Core sends as 470 x 86 frames, is too low for the
# graphics card. With a software encoder it records, whether or not workspace-shot
# probed the graphics card's before.
for args in "" "--encoder vah264enc"; do
    # shellcheck disable=SC2086 # two arguments or none
    got="$(run -- $args --size 470x86 | tail -1)"
    case "$got" in *"! x264enc "*"! mp4mux !"*) ;; *) fail "470 x 86 $args did not go to x264: $got" ;; esac
    grep -q "Saved to" "$TMP/notify" || fail "470 x 86 $args was not saved: $(cat "$TMP/notify")"
done
# The smallest and the largest size of the graphics card are still its own, and a
# screen wider than it takes goes to the processor.
for size in 128x128 4096x4096; do
    got="$(run -- --encoder vah264enc --size "$size" | tail -1)"
    case "$got" in *"! vah264enc "*) ;; *) fail "$size did not stay with the graphics card: $got" ;; esac
done
for size in 128x126 126x128 5120x1440; do
    got="$(run -- --encoder vah264enc --size "$size" | tail -1)"
    case "$got" in *"! x264enc "*) ;; *) fail "$size did not go to x264: $got" ;; esac
done
got="$(run -- --size 470x86x2 | tail -1)"
case "$got" in *"! vah264enc "*) ;; *) fail "a bad --size was used: $got" ;; esac

# The smallest picture for the selection's frame: none with a software encoder, the
# graphics card's without one. --probe still names the encoder only.
SOFTWARE="x264enc openh264enc vp9enc vp8enc"
probed() { # flag [env assignments...]
    local flag="$1"; shift
    env -i PATH="$TMP/bin" HOME="$TMP/home" "$@" "$BASH_BIN" "$SCRIPT" "$flag" 2>/dev/null
}
[ "$(probed --probe-min)" = "0 0" ] || fail "the minimum with x264: $(probed --probe-min)"
[ "$(probed --probe-min MISSING="$SOFTWARE")" = "128 128" ] ||
    fail "the minimum with the graphics card only: $(probed --probe-min MISSING="$SOFTWARE")"
[ "$(probed --probe-min MISSING=vah264enc)" = "0 0" ] || fail "the minimum without a graphics card"
[ "$(probed --probe MISSING="$SOFTWARE")" = vah264enc ] || fail "--probe: $(probed --probe MISSING="$SOFTWARE")"

# --- Failures --------------------------------------------------------------------

# Why no video came out, in plain words. The recorder ends with 1.
failed() { # expected words, [env assignments...] [-- recorder arguments...]
    local words="$1"; shift
    local envs=()
    while [ $# -gt 0 ] && [ "$1" != "--" ]; do envs+=("$1"); shift; done
    [ $# -gt 0 ] && shift
    : >"$TMP/notify"
    env -i PATH="$TMP/bin" HOME="$TMP/home" TMPDIR="$TMP/tmp" LOG="$TMP/log" NOTIFY="$TMP/notify" "${envs[@]}" \
        "$BASH_BIN" "$SCRIPT" "$@" </dev/null 2>"$TMP/stderr"
    [ $? -eq 1 ] || fail "$words: the recorder did not fail"
    grep -qF "$words" "$TMP/notify" || fail "$words: no such notice: $(cat "$TMP/notify")"
}
failed "Nothing was recorded: no video encoder here takes a picture of 470 x 86 pixels (the graphics card needs at least 128 x 128 pixels)." \
    MISSING="$SOFTWARE" -- --encoder vah264enc --size 470x86
failed "takes a picture of 5120 x 1440 pixels (the graphics card takes at most 4096 x 4096 pixels)." \
    MISSING="$SOFTWARE" -- --size 5120x1440
failed "The video was not saved: the disk is full." GST_SAYS="ERROR: No space left on the resource."
grep -q "No space left on the resource" "$TMP/stderr" || fail "GStreamer's words did not reach the log"
failed "The video was not saved: the video encoder did not take a picture of 640 x 480 pixels." \
    GST_SAYS="streaming stopped, reason not-negotiated (-4)" -- --size 640x480
failed "The video was not saved: no picture came from the screen." GST_SAYS="from element /GstPipeline:pipeline0/GstGDPDepay:gdpdepay0"
failed "The video was not saved: the video encoder crashed." GST_SAYS="Caught SIGSEGV" GST_RC=139
failed "The video was not saved: the video encoder stopped with an error." GST_SAYS="something else"
ls "$TMP/tmp/"workspace-recorder-* >/dev/null 2>&1 && fail "a file is left in the temporary folder"

# Nothing can be recorded: the recorder says so and ends, while Core still sends
# frames. Core sees the end and stops the recording.
ends() { # why [env assignments...]
    local why="$1"; shift
    : >"$TMP/notify"
    mkfifo "$TMP/frames"
    sleep 20 >"$TMP/frames" &
    local core=$!
    timeout 10 env -i PATH="$TMP/bin" HOME="$TMP/home" LOG="$TMP/log" NOTIFY="$TMP/notify" "$@" \
        "$BASH_BIN" "$SCRIPT" <"$TMP/frames" 2>/dev/null
    local rc=$?
    kill "$core" 2>/dev/null
    wait "$core" 2>/dev/null
    rm -f "$TMP/frames"
    [ "$rc" -eq 1 ] || fail "$why: the recorder did not end (exit $rc)"
    grep -q "Nothing was recorded" "$TMP/notify" || fail "$why: no notice: $(cat "$TMP/notify")"
}
ends "no encoder" MISSING="gdpdepay"
mkdir -p "$TMP/file/Videos"
: >"$TMP/file/Videos/Screencasts"
ends "no folder" HOME="$TMP/file"

# Two recorders in the same second: each has a file of its own. The first one waits
# for the sound server while the second one starts.
mkdir -p "$TMP/two"
rm "$TMP/bin/date"
printf '#!/bin/sh\necho 2026-01-02-030405\n' >"$TMP/bin/date"
sed -i 's/^case "${PACTL:-ok}" in down/sleep 1\n&/' "$TMP/bin/pactl"
ln -s "$(command -v sleep)" "$TMP/bin/sleep"
chmod +x "$TMP/bin/date"
for i in 1 2; do
    env -i PATH="$TMP/bin" HOME="$TMP/two" LOG="$TMP/log$i" NOTIFY="$TMP/notify$i" \
        "$BASH_BIN" "$SCRIPT" --audio desktop --start-ns 5 </dev/null 2>/dev/null &
done
wait
got="$(ls "$TMP/two/Videos/Screencasts" | tr '\n' ' ')"
[ "$got" = "Screencast-2026-01-02-030405-1.mp4 Screencast-2026-01-02-030405.mp4 " ] ||
    fail "two recorders in one second: $got"
# A folder that takes no file (root can write anywhere, so not as root).
mkdir -p "$TMP/shut/Videos/Screencasts"
chmod 555 "$TMP/shut/Videos/Screencasts"
[ -w "$TMP/shut/Videos/Screencasts" ] || ends "no file" HOME="$TMP/shut"

if [ -s "$TMP/fails" ]; then
    echo "$(wc -l <"$TMP/fails") check(s) failed" >&2
    exit 1
fi
echo "run-recorder.sh: all checks passed"
