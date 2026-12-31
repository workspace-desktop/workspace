#!/usr/bin/env bash
# Every package has the four files that keep the desktop alive when the memory is full.
# stage.sh lays out a package with empty programs, and the RPM recipe has to list the files.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
CONF=60-workspace-desktop.conf
SPEC="$ROOT/packaging/fedora/workspace-desktop.spec"
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir "$WORK/bin"
for program in workspace-core workspace-lock workspace-agent workspace-xsettings workspace-voice \
               workspace-scratch workspace-storage workspace-tmp workspace-usage workspace-picker \
               workspace-resolver workspace-resolver-ctl; do
    printf '#!/bin/sh\n' > "$WORK/bin/$program"
    chmod 755 "$WORK/bin/$program"
done

# What the files say, without the comments.
slice='[Slice] MemoryMin=512M'
declare -A want=(
    [system/user@.service.d]='[Service] OOMScoreAdjust=-100 MemoryMin=512M LimitMEMLOCK=8M:infinity'
    [system/user.slice.d]="$slice"
    [system/user-.slice.d]="$slice"
    [user/session.slice.d]="$slice"
)
for prefix in /usr /opt/workspace; do
    dest="$WORK/stage$prefix"
    bash "$ROOT/packaging/stage.sh" "$dest" --pam none --prefix "$prefix" --bin "$WORK/bin"
    units="$dest$prefix/lib/systemd"
    for folder in "${!want[@]}"; do
        file="$units/$folder/$CONF"
        [ -f "$file" ] || fail "no $prefix/lib/systemd/$folder/$CONF"
        [ "$(stat -c %a "$file")" = 644 ] || fail "$file has the wrong mode"
        got="$(grep -v '^#' "$file" | xargs)"
        [ "$got" = "${want[$folder]}" ] || fail "$folder says: $got"
    done
    [ "$(find "$units" -name "$CONF" | wc -l)" = 4 ] || fail "$prefix has more files than the four"
    # The user manager can't give less than its own score.
    grep -qx 'OOMScoreAdjust=-100' "$units/user/workspace-compositor.service" ||
        fail 'the compositor and the user manager need the same score'
done

lists() { grep -qxF "$1" "$SPEC" || fail "the RPM recipe has no line: $1"; }
for folder in "${!want[@]}"; do lists "%{_prefix}/lib/systemd/$folder/$CONF"; done
# RPM leaves a folder behind when no package owns it.
for folder in "${!want[@]}"; do lists "%dir %{_prefix}/lib/systemd/$folder"; done
echo 'memory files: ok'
