#!/usr/bin/env bash
# Makes the source archive for the RPM recipe from the current commit. It holds
# every crate too, because build services compile without network access.
#
#   packaging/source.sh VERSION OUTPUT-DIR
set -euo pipefail

[ $# = 2 ] || { sed -n '5p' "$0" | sed 's/^# *//' >&2; exit 2; }
NAME="workspace-v$1"
OUT="$(mkdir -p "$2" && cd "$2" && pwd)"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="$(mktemp -d "$OUT/.source.XXXXXX")"
trap 'rm -rf -- "$WORK"' EXIT

TIME="$(git -C "$ROOT" show -s --format=%ct HEAD)"
git -C "$ROOT" archive --prefix="$NAME/" HEAD | tar -C "$WORK" -xf -
cd "$WORK/$NAME"
{
    echo "version=$1"
    echo "commit=$(git -C "$ROOT" rev-parse HEAD)"
    echo "built=$(date -u -d "@$TIME" +%FT%TZ)"
} > desktop/BUILD-INFO
mkdir -p .cargo
cargo vendor --locked --versioned-dirs --manifest-path desktop/workspace-core/Cargo.toml \
    --sync desktop/workspace-voice/Cargo.toml --sync desktop/workspace-scratch/Cargo.toml \
    --sync desktop/workspace-storage/Cargo.toml --sync desktop/workspace-usage/Cargo.toml \
    --sync desktop/workspace-picker/Cargo.toml --sync desktop/workspace-resolver/Cargo.toml vendor > .cargo/config.toml 2> vendor.log || { cat vendor.log >&2; exit 1; }
mv vendor.log "$WORK/"
# The same commit gives the same archive.
tar -C "$WORK" --sort=name --mtime="@$TIME" --owner=0 --group=0 --numeric-owner -cf - "$NAME" \
    | zstd -q -T0 -10 -f -o "$OUT/$NAME.tar.zst"
echo "$OUT/$NAME.tar.zst"
