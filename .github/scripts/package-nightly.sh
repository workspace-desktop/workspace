#!/usr/bin/env bash
# Packs the checked-in tree plus the release binaries into one tarball the installer
# accepts with --no-build. Used by .github/workflows/nightly.yml; runnable by hand:
#
#   bash .github/scripts/package-nightly.sh nightly-20260910-abc123 dist
#
# Expects a release build in each binary crate.
set -euo pipefail

VERSION="${1:?version label, e.g. nightly-20260910-abc123}"
OUT="${2:-dist}"
ARCH="$(uname -m)"
ROOT="$(git rev-parse --show-toplevel)"
cd "$ROOT"

CORE="m0/the-core/target/release/the-core"
LOCK="m0/the-core/target/release/the-lock"
XSETTINGS="m0/the-core/target/release/workspace-xsettings"
SCRATCH="m0/the-scratch/target/release/workspace-scratch"
AGENT="m0/the-core/target/release/workspace-agent"
STORAGE="m0/the-storage/target/release/workspace-storage"
TMP="m0/the-storage/target/release/workspace-tmp"
USAGE="m0/the-usage/target/release/workspace-usage"
RESOLVER="m0/the-resolver/target/release/the-resolver"
RESOLVER_CTL="m0/the-resolver/target/release/the-resolver-ctl"
for bin in "$CORE" "$SCRATCH" "$LOCK" "$AGENT" "$STORAGE" "$TMP" "$USAGE" "$XSETTINGS" "$RESOLVER" "$RESOLVER_CTL"; do
    [ -x "$bin" ] || { echo "package-nightly: missing release binary $bin" >&2; exit 1; }
done

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
TREE="$STAGE/workspace-$VERSION"
mkdir -p "$TREE"

# The tree as committed, not the working copy: nothing a build left behind, nothing
# ignored, nothing untracked. Only what someone cloning the repository would get.
git archive --format=tar HEAD \
    | tar -x -C "$TREE"

# The installer looks for the compositor at <target dir>/release/the-core, where the
# target dir defaults to m0/the-core/target. Put the binaries where a source build
# would have left them so --no-build finds them without any extra flag.
install -Dm755 "$CORE" "$TREE/$CORE"
install -Dm755 "$SCRATCH" "$TREE/$SCRATCH"
install -Dm755 "$STORAGE" "$TREE/$STORAGE"
install -Dm755 "$TMP" "$TREE/$TMP"
install -Dm755 "$USAGE" "$TREE/$USAGE"
install -Dm755 "$AGENT" "$TREE/$AGENT"
install -Dm755 "$XSETTINGS" "$TREE/$XSETTINGS"
install -Dm755 "$LOCK" "$TREE/$LOCK"
if [ -f "$TREE/m0/the-voice/Cargo.toml" ]; then
    VOICE="m0/the-voice/target/release/the-voice"
    install -Dm755 "$VOICE" "$TREE/$VOICE"
fi
install -Dm755 "$RESOLVER" "$TREE/$RESOLVER"
install -Dm755 "$RESOLVER_CTL" "$TREE/$RESOLVER_CTL"

{
    echo "version=$VERSION"
    echo "commit=$(git rev-parse HEAD)"
    echo "built=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    echo "rustc=$(rustc --version)"
    echo "arch=$ARCH"
    echo "glibc=$(ldd --version | head -1)"
    echo "the-core-sha256=$(sha256sum "$CORE" | cut -d' ' -f1)"
} > "$TREE/m0/BUILD-INFO"

mkdir -p "$OUT"
# Named after the machine that built it, not a constant: a runner variable can
# point the workflow at an arm64 runner and the archive must say so.
TARBALL="$OUT/workspace-$VERSION-$ARCH.tar.zst"
tar --zstd -C "$STAGE" -cf "$TARBALL" "workspace-$VERSION"
( cd "$OUT" && sha256sum "$(basename "$TARBALL")" > "$(basename "$TARBALL").sha256" )
ls -l "$OUT"
