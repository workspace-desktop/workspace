#!/usr/bin/env bash
# The screen recorder. The Core starts it when workspace-shot asks for a recording and
# writes the frames to its stdin in GStreamer's data protocol (GDP, see
# workspace-core/src/recording.rs). It encodes them into
# ~/Videos/Screencasts/Screencast-<date>-<time>.mp4 and, once the Core closes the
# stream, finishes the file and sends a notification that says where it is.
#
#   run-recorder.sh [--audio none|desktop|desktop+mic] [--start-ns <ns>]
#                   [--encoder <name>] [--size <w>x<h>]
#                              record from stdin, with the sound the user picked.
#                              The Core writes the time of the stop to the descriptor
#                              WORKSPACE_STOP_FD, where rec-pipeline.js ends the sound
#   run-recorder.sh --probe    print the encoder it would use and exit 0, or print
#                              "none: <reason>" and exit 1
#   run-recorder.sh --probe-min
#                              print "<w> <h>", the smallest picture in pixels that
#                              any working encoder takes, or "0 0" when every size
#                              the Core records works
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
#
# --size is the size of the frames the Core is about to send. An encoder that does not
# take it is passed over: a graphics card often starts at 128 x 128 pixels, so a
# narrow area such as the bar goes to the processor.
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

# The size of the frames to record (--size), empty when not known.
SIZE_W=""
SIZE_H=""

# One frame through an encoder, to see that it works and not only that it is
# installed (a VA-API element can exist without a device that takes the job).
works() {
    timeout 10 gst-launch-1.0 -q -f videotestsrc num-buffers=2 \
        ! "video/x-raw,format=NV12,width=320,height=240,framerate=30/1" \
        ! $1 ! fakesink >/dev/null 2>&1
}

# What gst-inspect says about vah264enc, asked once. Fails when there is no such
# element.
VA_INFO=""
va_info() {
    [ -n "$VA_INFO" ] || VA_INFO="$(gst-inspect-1.0 --no-colors vah264enc 2>/dev/null)"
}

# Whether encoder $1 takes a picture of the size to record. Only the graphics card's
# has limits that matter, the others take every size the Core records. Sets VA_MIN_W,
# VA_MIN_H and, when the size is outside, BEYOND to the limit it misses.
BEYOND=""
VA_MIN_W=0
VA_MIN_H=0
fits() {
    [ "$1" = vah264enc ] && [ -n "$SIZE_W" ] || return 0
    local sink="${VA_INFO#*SINK template}" max_w=99999 max_h=99999
    sink="${sink%%SRC template*}"
    if [[ $sink =~ width:\ \[\ ([0-9]+),\ ([0-9]+) ]]; then
        VA_MIN_W=${BASH_REMATCH[1]}
        max_w=${BASH_REMATCH[2]}
    fi
    if [[ $sink =~ height:\ \[\ ([0-9]+),\ ([0-9]+) ]]; then
        VA_MIN_H=${BASH_REMATCH[1]}
        max_h=${BASH_REMATCH[2]}
    fi
    if [ "$SIZE_W" -lt "$VA_MIN_W" ] || [ "$SIZE_H" -lt "$VA_MIN_H" ]; then
        BEYOND="needs at least $VA_MIN_W x $VA_MIN_H pixels"
        return 1
    fi
    if [ "$SIZE_W" -gt "$max_w" ] || [ "$SIZE_H" -gt "$max_h" ]; then
        BEYOND="takes at most $max_w x $max_h pixels"
        return 1
    fi
}

# Prints the settings that make vah264enc keep one quality, whatever happens on the
# screen. Left alone it keeps one bit rate: it fills up still pictures with padding
# (690 MB for 3 minutes of 1440p) and blurs quick movement. Not every driver has every
# mode, and gst-launch refuses one that is missing, so ask first. Without any of them
# it keeps its bit rate. Fails when there is no vah264enc.
#
# The numbers go from 0 to 51, and lower is better. The first one is for whole
# pictures, which the ones after them build on. At 16 and 18 a page of small text that
# slides by scores as well as with x264 at 20 below (VMAF 98.4 of 100), and a moving
# desktop takes about half the space of before.
#
# The other two are for speed. A new picture must be done within 16.7 ms, and an AMD
# card leaves its video engine at a third of its speed when one picture comes at a
# time. Comparing with one earlier picture and target-usage 3 takes 10 ms there for
# 1440p. The defaults take 40 ms, and the file is 2 percent smaller and looks the same.
# (Mesa reads target-usage as bits, where 3 is "balanced" and the default 4 is slow. On
# an Intel card it is a scale from 1 to 7.)
va_quality() {
    local fast=" ref-frames=1 target-usage=3"
    case "$VA_INFO" in
        *"): cqp "*) echo "$fast rate-control=cqp qpi=16 qpp=18" ;;
        *"): icq "*) echo "$fast rate-control=icq qpi=18" ;;
        *"): qvbr "*) echo "$fast rate-control=qvbr qpi=18" ;;
        *) echo "$fast" ;;
    esac
}

# Sets ENC (the GStreamer chain after the depayloader), MUX and EXT.
# The frames arrive as NV12 in BT.709, which VA-API and x264 take as they are. The
# others want the same colors in another order. x264enc has threads of its own.
#
# x264 keeps one quality too, but its "bitrate" (2 Mbit/s if not set) is a hard limit
# on top, and it turned every movement into blocks. The same goes for VP9 and VP8,
# which aim for even less. "ultrafast" at 20 looks better than "superfast" at 22 and
# takes less time. OpenH264 has a fixed bit rate (8 Mbit/s).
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
    local i420="videoconvert n-threads=2 ! video/x-raw,format=I420"
    local entries=(
        "vah264enc|vah264enc|mp4mux|mp4"
        "x264enc|x264enc threads=0 speed-preset=ultrafast tune=zerolatency pass=qual quantizer=20 bitrate=50000 ! h264parse|mp4mux|mp4"
        "openh264enc|$i420 ! openh264enc complexity=low bitrate=8000000 ! h264parse|mp4mux|mp4"
        "vp9enc|$i420 ! vp9enc deadline=1 cpu-used=8 row-mt=true end-usage=cq cq-level=24 target-bitrate=50000000|webmmux|webm"
        "vp8enc|$i420 ! vp8enc deadline=1 cpu-used=8 end-usage=cq cq-level=12 target-bitrate=50000000|webmmux|webm"
    )
    local name chain mux ext entry va
    # Reuse the encoder workspace-shot already probed, skipping the start-up test encode.
    if [ -z "$skip" ] && [ -n "${PROBED_ENCODER:-}" ]; then
        for entry in "${entries[@]}"; do
            IFS='|' read -r name chain mux ext <<<"$entry"
            [ "$name" = "$PROBED_ENCODER" ] || continue
            if [ "$name" = vah264enc ]; then
                va_info && fits "$name" || break
                va="$(va_quality)"
                chain="vah264enc$va ! h264parse"
            fi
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
        if [ "$name" = vah264enc ]; then
            va_info && fits "$name" || continue
            va="$(va_quality)"
            chain="vah264enc$va ! h264parse"
        fi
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
    if [ -n "$BEYOND" ]; then
        REASON="no video encoder here takes a picture of $SIZE_W x $SIZE_H pixels (the graphics card $BEYOND)"
    fi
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
    elif ! have audiomixer || ! have audioconvert || ! have audioresample || ! have appsink || ! have appsrc; then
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
    local video="fdsrc fd=0 blocksize=1048576 ! gdpdepay name=video-in ! $FRAMES ! $ENC ! $hold ! mux."
    local fmt="${AENC_FMT:-S16LE}"
    local caps="audio/x-raw,format=$fmt,rate=48000,channels=2"
    local raw="audioconvert ! audioresample ! $caps"
    local src="pulsesrc client-name=workspace-recorder provide-clock=false"
    # On a still screen a frame comes only every five seconds, and mp4mux takes no
    # sound between them. The sound has to wait here. With a time limit the sound
    # server would drop what somebody says over a still picture.
    local out="queue name=audio-out max-size-buffers=0 max-size-bytes=33554432 max-size-time=0 ! mux."
    local aqueue="queue max-size-buffers=0 max-size-bytes=0 max-size-time=200000000"
    # rec-pipeline.js carries the sound over this gap, so that it ends with the recording.
    # It sends the end of the stream itself, and must not wait then for its own reading.
    # Fraunhofer's encoder takes two channels only when it knows that they are left and right.
    local gate="appsink name=sound-out sync=false async=false wait-on-eos=false appsrc name=sound-in format=time caps=$caps,channel-mask=(bitmask)0x3,layout=interleaved"
    local sound
    case "$AUDIO" in
        desktop)
            sound="$src name=audio-desktop device=@DEFAULT_MONITOR@ ! $raw ! $gate ! $AENC ! $out"
            ;;
        desktop+mic)
            sound="$src name=audio-desktop device=@DEFAULT_MONITOR@ ! $raw ! $aqueue ! mix."
            sound="$sound $src name=audio-mic ! $raw ! $aqueue ! mix."
            sound="$sound audiomixer name=mix start-time-selection=first latency=100000000"
            # Stereo into the encoder too: left to itself, an AAC encoder settles on mono.
            sound="$sound ! $caps ! $gate ! $AENC ! $out"
            ;;
        *) return 1 ;;
    esac
    echo "$video $sound $MUX name=mux ! filesink $(location "$1")"
}

# Why the video could not be written, in plain words, from what GStreamer said ($1)
# and its exit status ($2).
why() {
    local size=""
    [ -z "$SIZE_W" ] || size=" of $SIZE_W x $SIZE_H pixels"
    case "$1" in
        *"No space left on"* | *"Disk quota exceeded"*) echo "the disk is full" ;;
        *not-negotiated*) echo "the video encoder did not take a picture$size" ;;
        *GstGDPDepay*) echo "no picture came from the screen" ;;
        *)
            if [ "$2" -ge 128 ]; then
                echo "the video encoder crashed"
            elif [ "$2" -eq 0 ]; then
                echo "the file could not be saved"
            else
                echo "the video encoder stopped with an error"
            fi
            ;;
    esac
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

if [ "${1:-}" = "--probe-min" ]; then
    # 64 is the smallest side the Core records (recording.rs, MIN_SIDE).
    SIZE_W=64
    SIZE_H=64
    if pick || [ -z "$BEYOND" ]; then echo "0 0"; else echo "$VA_MIN_W $VA_MIN_H"; fi
    exit 0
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
        --size)
            if [[ ${2:-} =~ ^([1-9][0-9]{0,4})x([1-9][0-9]{0,4})$ ]]; then
                SIZE_W=${BASH_REMATCH[1]}
                SIZE_H=${BASH_REMATCH[2]}
            else
                echo "run-recorder: bad --size" >&2
            fi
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

# A few frames may wait for the encoder, so a moment in which other programs keep it
# from its work costs no pictures. A frame is 3 MB at 1080p and 5.5 MB at 1440p. When
# they are all full, the Core drops frames, never this.
#
# gdpdepay asks what comes after it for the memory to put a frame in. vah264enc
# offers the graphics card's, where gdpdepay cannot write, and it crashes. identity
# keeps the question from the encoder.
FRAMES="identity drop-allocation=true ! queue max-size-buffers=4 max-size-bytes=0 max-size-time=0"

# Every frame is a block of several megabytes that one thread allocates and another
# frees. glibc gives blocks that large back to the kernel each time and gets new, empty
# ones for the next frame, which cost more time than all the rest. Up to 32 MB (older
# versions refuse a higher threshold) they now come from the heap and stay there. One
# heap for all threads, or each one would keep a set of its own. A tunable that is
# already set wins.
for t in mmap_threshold=33554432 trim_threshold=268435456 arena_max=1; do
    case ":${GLIBC_TUNABLES:-}:" in
        *":glibc.malloc.${t%=*}="*) ;;
        *) export GLIBC_TUNABLES="${GLIBC_TUNABLES:+${GLIBC_TUNABLES}:}glibc.malloc.$t" ;;
    esac
done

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
# What GStreamer complains about, kept to say why when no video comes out. It goes on
# to the session log after the recording. In English, so that why() can read it.
errors="$(mktemp "${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}/workspace-recorder-errors-XXXXXX")" || errors=/dev/null
rc=1
if [ "$AUDIO" != none ]; then
    # rec-pipeline.js: the sound on the Core's time line, ended with the video.
    # Exit 2: something failed and nothing was read yet, so the same stream is recorded
    # without sound below. The same goes for 126 and 127, when gjs did not even start.
    # Disable SpiderMonkey's JIT: this runner has no hot JS loops, so JIT code pages only
    # add RSS.
    # Systems with ananicy, such as CachyOS, give every program named gjs a low priority
    # because GNOME's helpers run in it. Here it encodes a video, so it starts through a
    # link with another name.
    gjs="$(command -v gjs 2>/dev/null)"
    if links="$(mktemp -d "${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}/workspace-recorder-XXXXXX")"; then
        trap 'rm -f "$links/workspace-rec"; rmdir "$links"' EXIT
        ln -s "$gjs" "$links/workspace-rec" && gjs="$links/workspace-rec"
    fi
    lost="$(LANGUAGE=C LC_ALL=C.UTF-8 GJS_DISABLE_JIT=1 "$gjs" -m "$(dirname "$0")/rec-pipeline.js" "$START_NS" "$(pipeline_for "$part")" 2>"$errors")"
    rc=$?
    case "$lost" in
        sound-lost:*) sound_note=" The sound stopped early: ${lost#sound-lost: }." ;;
    esac
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 126 ] || [ "$rc" -eq 127 ]; then
        sound_note=" Recorded without sound: it could not start."
        AUDIO=none
    fi
fi
if [ "$AUDIO" = none ]; then
    # -f: no fault handler, which would otherwise spin forever after a crash.
    # fdsrc ends the stream when the Core closes the pipe; the muxer then writes its
    # index and gst-launch exits 0.
    # shellcheck disable=SC2086 # ENC and FRAMES are pipeline descriptions, split on purpose
    LANGUAGE=C LC_ALL=C.UTF-8 gst-launch-1.0 -q -f fdsrc fd=0 blocksize=1048576 ! gdpdepay ! $FRAMES ! $ENC ! $MUX ! filesink "$(location "$part")" 2>>"$errors"
    rc=$?
fi
said=""
if [ "$errors" != /dev/null ]; then
    said="$(<"$errors")"
    rm -f "$errors"
    [ -z "$said" ] || printf '%s\n' "$said" >&2
fi
if [ "$rc" -eq 0 ] && [ -s "$part" ] && mv -f "$part" "$out"; then
    shown="${out/#$HOME/\~}"
    notify "Screen recording saved" "Saved to $shown.$sound_note" media-record-symbolic
    timeout 5 gjs -m "$(dirname "$0")/remember.js" "$out" </dev/null >&2 || true
    exit 0
fi
rm -f "$part"
echo "run-recorder: no video (encoder $ENCODER, exit $rc)" >&2
notify "Screen recording failed" "The video was not saved: $(why "$said" "$rc")." dialog-error-symbolic
exit 1
