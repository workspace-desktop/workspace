#!/usr/bin/env bash
# Run under dbus-run-session with the compiled turn test binary as argument.
# The policy-only profile has no hardware monitors.
set -eu
binary=${1:?pass the turn test executable}
root=$(mktemp -d /tmp/voice-pipewire-XXXXXXXX)
export HOME="$root" XDG_RUNTIME_DIR="$root" PIPEWIRE_RUNTIME_DIR="$root"
export XDG_CONFIG_HOME="$root/config" XDG_STATE_HOME="$root/state" XDG_DATA_HOME="$root/data"
export PIPEWIRE_REMOTE=voice-test
unset PIPEWIRE_CORE PIPEWIRE_CONFIG_DIR PIPEWIRE_CONFIG_NAME PIPEWIRE_CONFIG_PREFIX
mkdir -p "$XDG_CONFIG_HOME/pipewire/pipewire.conf.d"
cat > "$XDG_CONFIG_HOME/pipewire/pipewire.conf.d/test.conf" <<'CONF'
context.properties = { core.name = voice-test }
context.spa-libs = { audiotestsrc = audiotestsrc/libspa-audiotestsrc }
CONF
pipewire >"$root/pipewire.log" 2>&1 & daemon=$!
cleanup() {
    if [[ -n ${policy:-} ]]; then
        kill -CONT "$policy" || true
        kill "$policy" || true
    fi
    kill -CONT "$daemon" || true
    kill "$daemon" || true
    wait || true
    rm -rf -- "$root"
}
trap cleanup EXIT
sleep .3
wireplumber -p policy >"$root/policy.log" 2>&1 & policy=$!
sleep .5
check() {
    VOICE_CASE="$1" "$binary" --ignored --exact private_microphone --nocapture
}
check none
pw-cli create-node adapter '{ factory.name=audiotestsrc node.name=alsa_input.test node.description="AVMatrix VC12 4K HDMI Capture" media.class=Audio/Source object.linger=true adapter.auto-port-config={ mode=dsp monitor=true position=preserve } }'
sleep .5
# The first snapshot must include sources and the system input that already exist.
read -r -t 3 first < <("$(dirname "$binary")/../workspace-voice" --watch-microphones)
[[ $first == *'"name":"alsa_input.test"'* && $first == *'"default":"alsa_input.test"'* ]]
wpctl set-mute @DEFAULT_AUDIO_SOURCE@ 1
check silent
check cold
check renamed
check missing
# Pin the source explicitly. Pausing policy stalls links and default metadata.
kill -STOP "$policy"
# The list must also arrive while nobody can name the system input.
read -r -t 5 first < <("$(dirname "$binary")/../workspace-voice" --watch-microphones)
[[ $first == *'"name":"alsa_input.test"'* && $first == *'"default":null'* ]]
# Without an answer from PipeWire the watcher must end, not wait for ever.
kill -STOP "$daemon"
result=0
timeout 6 "$(dirname "$binary")/../workspace-voice" --watch-microphones || result=$?
kill -CONT "$daemon"
[[ $result == 1 ]]
check cancel
check stalled
(sleep 2.5; kill -CONT "$policy") &
check late
pw-metadata -d -n default 0 default.audio.source
(sleep 2.5; pw-metadata -n default 0 default.audio.source '{"name":"alsa_input.test"}' Spa:String:JSON) &
check metadata
# Two sources share the same label. The remaining one must never take over.
pw-cli create-node adapter '{ factory.name=audiotestsrc node.name=alsa_input.second node.description="AVMatrix VC12 4K HDMI Capture" media.class=Audio/Source object.linger=true adapter.auto-port-config={ mode=dsp monitor=true position=preserve } }'
(sleep .5; pw-cli destroy alsa_input.test) &
check lost
check remaining
