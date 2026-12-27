#!/usr/bin/env bash
# The screen recorder. The Core starts it when workspace-shot asks for a recording and
# writes the frames to its stdin in GStreamer's data protocol (GDP, see
# workspace-core/src/recording.rs). It encodes them into
# ~/Videos/Screencasts/Screencast-<date>-<time>.mp4 and, once the Core closes the
# stream, finishes the file and sends a notification that says where it is.
#
#   run-recorder.sh [--audio none|desktop|desktop+mic] [--start-ns <ns>]
#                   [--encoder <name>]
#                              record from stdin, with the sound the user picked
#   run-recorder.sh --probe    print the encoder it would use and exit 0, or print
#                              "none: <reason>" and exit 1
#   run-recorder.sh --probe-audio
#                              print which sound choices can work, one per line:
#                              "desktop ok" or "desktop no <reason>", then the same
#                              for "desktop+mic". It never opens a device.
#
# Sound: desktop is what the default output plays (its monitor), desktop+mic mixes
# the default microphone in. Both go through PulseAudio's protocol (pipewire-pulse
# on PipeWire) into one AAC track in MP4, or Opus in WebM. --start-ns is the Core's
# start on the monotonic clock; rec-pipeline.js lines the sound up with it. A choice
# that cannot work when the recording starts drops what is missing and says so in
# the final notification, and sound that cannot start means a recording without it.
#
# Encoders, best first: VA-API H.264 (the GPU), x264, OpenH264, all into MP4, then
# VP9 or VP8 into WebM. WORKSPACE_RECORDER_ENCODER=<name> skips the ones before it
# (for tests and for a GPU encoder that misbehaves).
set -u

GST_ELEMENTS=""
GST_ELEMENTS_LOADED=0

# Load the full GStreamer element list once so have() avoids spawning gst-inspect
# for every element. Falls back to --exists if the list is empty (for stub tools).
load_gst_elements() {
    [ "$GST_ELEMENTS_LOADED" -eq 1 ] && return 0
    GST_ELEMENTS_LOADED=1
    local list
    list="$(gst-inspect-1.0 --sort=none --no-colors 2>/dev/null | sed -n 's/^[^:]*:  \([^:]*\):.*/\1/p')"
    if [ -n "$list" ]; then
        GST_ELEMENTS=$'\n'"$list"$'\n'
    fi
}

have() {
    load_gst_elements
    if [ -n "$GST_ELEMENTS" ]; then
        case "$GST_ELEMENTS" in *$'\n'"$1"$'\n'*) return 0 ;; *) return 1 ;; esac
    fi
    gst-inspect-1.0 --exists "$1" 2>/dev/null
}

# One frame through an encoder, to see that it works and not only that it is
# installed (a VA-API element can exist without a device that takes the job).
works() {
    timeout 10 gst-launch-1.0 -q -f videotestsrc num-buffers=2 \
        ! "video/x-raw,format=RGBA,width=320,height=240,framerate=30/1" \
        ! $1 ! fakesink >/dev/null 2>&1
}

# Sets ENC (the GStreamer chain after the depayloader), MUX and EXT.
# The frames arrive as RGBA and every encoder wants YUV, so videoconvert comes
# first. For VA-API it runs on the CPU too: vapostproc, which would convert on the
# GPU, crashed on every buffer that came out of gdpdepay (GStreamer 1.26), even
# with a videoconvert in front. The queue lets it convert the next frame while
# vah264enc takes this one. In turn, the two are too slow for 1440p at 60 frames a
# second. x264enc has threads of its own.
pick() {
    if ! command -v gst-launch-1.0 >/dev/null 2>&1; then
        REASON="gst-launch-1.0 is not installed (GStreamer tools)"
        return 1
    fi
    if ! have gdpdepay; then
        REASON="the GStreamer gdp plugin is not installed (gst-plugins-bad)"
        return 1
    fi
    if ! have videoconvert; then
        REASON="the GStreamer videoconvert plugin is not installed (gst-plugins-base)"
        return 1
    fi
    local skip="${WORKSPACE_RECORDER_ENCODER:-}"
    local entries=(
        "vah264enc|videoconvert n-threads=0 ! video/x-raw,format=NV12 ! queue max-size-buffers=1 max-size-bytes=0 max-size-time=0 ! vah264enc ! h264parse|mp4mux|mp4"
        "x264enc|videoconvert n-threads=0 ! video/x-raw,format=I420 ! x264enc threads=0 speed-preset=superfast tune=zerolatency pass=qual quantizer=22 ! h264parse|mp4mux|mp4"
        "openh264enc|videoconvert ! video/x-raw,format=I420 ! openh264enc complexity=low bitrate=8000000 ! h264parse|mp4mux|mp4"
        "vp9enc|videoconvert ! video/x-raw,format=I420 ! vp9enc deadline=1 cpu-used=8 row-mt=true|webmmux|webm"
        "vp8enc|videoconvert ! video/x-raw,format=I420 ! vp8enc deadline=1 cpu-used=8|webmmux|webm"
    )
    local name chain mux ext entry
    # Reuse the encoder workspace-shot already probed, skipping the start-up test encode.
    if [ -z "$skip" ] && [ -n "${PROBED_ENCODER:-}" ]; then
        for entry in "${entries[@]}"; do
            IFS='|' read -r name chain mux ext <<<"$entry"
            [ "$name" = "$PROBED_ENCODER" ] || continue
            have "$name" || break
            have "$mux" || break
            case "$mux" in mp4mux) have h264parse || break ;; esac
            ENC="$chain"
            MUX="$mux"
            EXT="$ext"
            ENCODER="$name"
            return 0
        done
    fi
    for entry in "${entries[@]}"; do
        IFS='|' read -r name chain mux ext <<<"$entry"
        if [ -n "$skip" ] && [ "$name" != "$skip" ]; then continue; fi
        skip=""
        have "$name" || continue
        have "$mux" || continue
        case "$mux" in mp4mux) have h264parse || continue ;; esac
        works "$chain" || continue
        ENC="$chain"
        MUX="$mux"
        EXT="$ext"
        ENCODER="$name"
        return 0
    done
    REASON="no working video encoder (install gst-plugins-ugly for x264, or VA-API drivers)"
    return 1
}

# Sets AENC (the chain from raw sound to the muxer) and AENC_FMT (its native raw
# sample format) for $1 (the muxer pick() chose). AAC for MP4 (QuickTime and phones
# play it), Opus otherwise; MP4 takes Opus too.
pick_audio_encoder() {
    local enc name fmt chain
    if [ "$1" = mp4mux ]; then
        for enc in \
            "fdkaacenc|S16LE|fdkaacenc bitrate=160000 ! aacparse" \
            "avenc_aac|F32LE|avenc_aac bitrate=160000 ! aacparse" \
            "faac|S16LE|faac bitrate=160000 ! aacparse"; do
            IFS='|' read -r name fmt chain <<<"$enc"
            if have "$name" && have aacparse; then
                AENC="$chain"
                AENC_FMT="$fmt"
                return 0
            fi
        done
    fi
    if have opusenc; then
        AENC="opusenc bitrate=128000"
        AENC_FMT="S16LE"
        return 0
    fi
    return 1
}

# Which sound choices can work now. Sets DESKTOP_WHY and MIC_WHY, empty when that
# part works. Reads the defaults only: no device is opened, so the microphone is
# never touched before the user picks it and starts a recording.
check_audio() {
    DESKTOP_WHY=""
    MIC_WHY=""
    local why="" info sink source
    if ! have pulsesrc; then
        why="the GStreamer PulseAudio plugin is not installed (gst-plugins-good)"
    elif ! have audiomixer || ! have audioconvert || ! have audioresample; then
        why="the GStreamer audio plugins are not installed (gst-plugins-base)"
    elif ! have fdkaacenc && ! have avenc_aac && ! have faac && ! have opusenc; then
        why="no sound encoder (install the GStreamer Opus plugin)"
    elif ! command -v gjs >/dev/null 2>&1; then
        why="gjs is not installed"
    elif ! command -v pactl >/dev/null 2>&1; then
        why="pactl is not installed (pipewire-pulse or pulseaudio utilities)"
    elif ! info="$(LC_ALL=C timeout 3 pactl info 2>/dev/null)"; then
        why="no sound server is running"
    fi
    if [ -n "$why" ]; then
        DESKTOP_WHY="$why"
        MIC_WHY="$why"
        return
    fi
    local line
    sink=""
    source=""
    while IFS= read -r line; do
        case "$line" in
            "Default Sink: "*) sink="${line#Default Sink: }" ;;
            "Default Source: "*) source="${line#Default Source: }" ;;
        esac
    done <<< "$info"
    case "$sink" in
        "" | auto_null | "@DEFAULT_SINK@") DESKTOP_WHY="no sound output" ;;
    esac
    # A monitor as the default source means there is no microphone.
    case "$source" in
        "" | auto_null* | *.monitor | "@DEFAULT_SOURCE@") MIC_WHY="no microphone" ;;
    esac
    # The microphone choice records the desktop too.
    if [ -z "$MIC_WHY" ] && [ -n "$DESKTOP_WHY" ]; then MIC_WHY="$DESKTOP_WHY"; fi
}

# The file $1 as a value in a pipeline description.
location() {
    local file="${1//\\/\\\\}"
    printf 'location="%s"' "${file//\"/\\\"}"
}

# The pipeline description for recording with sound ($AUDIO: desktop or
# desktop+mic), with $ENC, $MUX, $AENC, $AENC_FMT and the file $1, for
# rec-pipeline.js. The names are what that script looks for. Every sound source is
# converted to 48 kHz stereo in the encoder's native sample format; audiomixer adds
# the microphone to the desktop, starting at the first sound that arrives.
pipeline_for() {
    # The muxer waits for both streams. The queue after the video encoder holds up to
    # 1.5 seconds or 8 MB of encoded data, so sound that comes a little later does not
    # stall the frame reads, without unbounded growth.
    local hold="queue max-size-buffers=0 max-size-bytes=8388608 max-size-time=1500000000"
    # Hold at most one raw RGBA frame (8 to 10 MB at 1080p/1250p); the Core already
    # pools frames and drops on backpressure.
    local vqueue="queue max-size-buffers=1 max-size-bytes=0 max-size-time=0"
    local video="fdsrc fd=0 blocksize=1048576 ! gdpdepay name=video-in ! $vqueue ! $ENC ! $hold ! mux."
    local fmt="${AENC_FMT:-S16LE}"
    local caps="audio/x-raw,format=$fmt,rate=48000,channels=2"
    local raw="audioconvert ! audioresample ! $caps"
    local src="pulsesrc client-name=workspace-recorder provide-clock=false"
    # On a still screen a frame comes only every five seconds, and mp4mux takes no
    # sound between them. The sound has to wait here. With a time limit the sound
    # server would drop what somebody says over a still picture.
    local out="queue name=audio-out max-size-buffers=0 max-size-bytes=33554432 max-size-time=0 ! mux."
    local aqueue="queue max-size-buffers=0 max-size-bytes=0 max-size-time=200000000"
    local sound
    case "$AUDIO" in
        desktop)
            sound="$src name=audio-desktop device=@DEFAULT_MONITOR@ ! $raw ! $AENC ! $out"
            ;;
        desktop+mic)
            sound="$src name=audio-desktop device=@DEFAULT_MONITOR@ ! $raw ! $aqueue ! mix."
            sound="$sound $src name=audio-mic ! $raw ! $aqueue ! mix."
            sound="$sound audiomixer name=mix start-time-selection=first latency=100000000"
            # Stereo into the encoder too: left to itself, an AAC encoder settles on mono.
            sound="$sound ! $caps ! $AENC ! $out"
            ;;
        *) return 1 ;;
    esac
    echo "$video $sound $MUX name=mux ! filesink $(location "$1")"
}

notify() { # summary body icon
    gdbus call --session --dest org.freedesktop.Notifications \
        --object-path /org/freedesktop/Notifications \
        --method org.freedesktop.Notifications.Notify \
        "Screenshot" 0 "$3" "$1" "$2" '[]' '{}' 8000 >/dev/null 2>&1 || true
}

if [ "${1:-}" = "--probe" ]; then
    if pick; then
        echo "$ENCODER"
        exit 0
    fi
    echo "none: $REASON"
    exit 1
fi

if [ "${1:-}" = "--probe-audio" ]; then
    check_audio
    if [ -z "$DESKTOP_WHY" ]; then echo "desktop ok"; else echo "desktop no $DESKTOP_WHY"; fi
    if [ -z "$MIC_WHY" ]; then echo "desktop+mic ok"; else echo "desktop+mic no $MIC_WHY"; fi
    exit 0
fi

AUDIO=none
START_NS=""
PROBED_ENCODER=""
while [ $# -gt 0 ]; do
    case "$1" in
        --audio)
            case "${2:-}" in
                none | desktop | desktop+mic) AUDIO="$2" ;;
                *) echo "run-recorder: unknown --audio '${2:-}', recording without sound" >&2 ;;
            esac
            shift 2 || shift
            ;;
        --start-ns)
            case "${2:-}" in
                "" | *[!0-9]*) echo "run-recorder: bad --start-ns" >&2 ;;
                *) START_NS="$2" ;;
            esac
            shift 2 || shift
            ;;
        --encoder)
            case "${2:-}" in
                vah264enc | x264enc | openh264enc | vp9enc | vp8enc) PROBED_ENCODER="$2" ;;
                *) echo "run-recorder: unknown --encoder '${2:-}'" >&2 ;;
            esac
            shift 2 || shift
            ;;
        *)
            echo "run-recorder: unknown argument '$1'" >&2
            shift
            ;;
    esac
done

if ! pick; then
    echo "run-recorder: $REASON" >&2
    notify "Screen recording failed" "Nothing was recorded: $REASON." dialog-error-symbolic
    exit 1 # the Core sees it within a second and ends the recording
fi

videos="$(xdg-user-dir VIDEOS 2>/dev/null || true)"
if [ -z "$videos" ] || [ "$videos" = "$HOME" ]; then videos="$HOME/Videos"; fi
dir="$videos/Screencasts"
if ! mkdir -p -- "$dir"; then
    echo "run-recorder: cannot create $dir" >&2
    notify "Screen recording failed" "Nothing was recorded: the folder ${dir/#$HOME/\~} could not be made." dialog-error-symbolic
    exit 1
fi
name="Screencast-$(date +%Y-%m-%d-%H%M%S)"
out="$dir/$name.$EXT"
# The .part file is made here, before the slower sound checks, and only when it does
# not exist (noclobber): another recorder that starts in the same second sees it.
n=1
until [ ! -e "$out" ] && (set -C && : >"$out.part") 2>/dev/null; do
    if [ ! -e "$out" ] && [ ! -e "$out.part" ]; then
        echo "run-recorder: cannot write to $dir" >&2
        notify "Screen recording failed" "Nothing was recorded: no file could be made in ${dir/#$HOME/\~}." dialog-error-symbolic
        exit 1
    fi
    out="$dir/$name-$n.$EXT"
    n=$((n + 1))
done
part="$out.part"

# Every frame is a block of several megabytes (8 MB at 1080p) that one thread
# allocates and another frees. With glibc's dynamic mmap threshold such blocks soon
# come from the heap and stay there, one set per thread: gst-launch grew to about
# 200 MB recording 1080p, against about 100 MB with a fixed threshold, where each
# block is a mapping of its own and goes back to the kernel when freed. Appended to
# any tunables already set; a threshold that is already set wins.
case ":${GLIBC_TUNABLES:-}:" in
    *:glibc.malloc.mmap_threshold=*) ;;
    *) export GLIBC_TUNABLES="${GLIBC_TUNABLES:+${GLIBC_TUNABLES}:}glibc.malloc.mmap_threshold=1048576" ;;
esac

# The sound the user picked, less what cannot work now (a microphone unplugged
# since the tool opened). What was dropped goes into the final notification.
sound_note=""
if [ "$AUDIO" != none ]; then
    check_audio
    if [ "$AUDIO" = desktop+mic ] && [ -n "$MIC_WHY" ]; then
        if [ -z "$DESKTOP_WHY" ]; then
            AUDIO=desktop
            sound_note=" Recorded without the microphone: $MIC_WHY."
        else
            AUDIO=none
            sound_note=" Recorded without sound: $MIC_WHY."
        fi
    elif [ "$AUDIO" = desktop ] && [ -n "$DESKTOP_WHY" ]; then
        AUDIO=none
        sound_note=" Recorded without sound: $DESKTOP_WHY."
    fi
    if [ "$AUDIO" != none ] && ! pick_audio_encoder "$MUX"; then
        AUDIO=none
        sound_note=" Recorded without sound: no sound encoder."
    fi
    if [ "$AUDIO" != none ] && [ -z "$START_NS" ]; then
        AUDIO=none
        sound_note=" Recorded without sound: the start time was missing."
    fi
fi

echo "run-recorder: $ENCODER into $out, sound: $AUDIO" >&2
rc=1
if [ "$AUDIO" != none ]; then
    # rec-pipeline.js: the sound on the Core's time line, ended with the video.
    # Exit 2: the sound could not start and nothing was read yet, so the same
    # stream is recorded without it below. Disable SpiderMonkey's JIT: this runner
    # has no hot JS loops, so JIT code pages only add RSS.
    lost="$(GJS_DISABLE_JIT=1 gjs -m "$(dirname "$0")/rec-pipeline.js" "$START_NS" "$(pipeline_for "$part")")"
    rc=$?
    case "$lost" in
        sound-lost:*) sound_note=" The sound stopped early: ${lost#sound-lost: }." ;;
    esac
    if [ "$rc" -eq 2 ]; then
        sound_note=" Recorded without sound: it could not start."
        AUDIO=none
    fi
fi
if [ "$AUDIO" = none ]; then
    # -f: no fault handler, which would otherwise spin forever after a crash.
    # fdsrc ends the stream when the Core closes the pipe; the muxer then writes its
    # index and gst-launch exits 0. The queue lets the encoder fall behind briefly
    # without stalling the reads; the Core drops frames, never this.
    # shellcheck disable=SC2086 # ENC is a pipeline description, split on purpose
    gst-launch-1.0 -q -f fdsrc fd=0 blocksize=1048576 ! gdpdepay \
        ! queue max-size-buffers=1 max-size-bytes=0 max-size-time=0 \
        ! $ENC ! $MUX ! filesink "$(location "$part")"
    rc=$?
fi
if [ "$rc" -eq 0 ] && [ -s "$part" ] && mv -f "$part" "$out"; then
    shown="${out/#$HOME/\~}"
    notify "Screen recording saved" "Saved to $shown.$sound_note" media-record-symbolic
    exit 0
fi
rm -f "$part"
notify "Screen recording failed" "The video could not be written (encoder $ENCODER, exit $rc)." dialog-error-symbolic
exit 1
