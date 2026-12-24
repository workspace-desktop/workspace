#!/usr/bin/env bash
# Builds four archives with bsdtar and runs extensions-install.test.js against
# them in a throwaway XDG_DATA_HOME and shell root, so nothing lands in the real
# extension dir.
#
#   bash workspace-settings/tests/extensions-install.test.sh
set -eu
# The root fixtures below are judged by their modes; a permissive umask must
# not make a trusted root look writable to others.
umask 022
HERE="$(cd "$(dirname "$0")" && pwd)"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
mkdir -p "$T/data" "$T/src/sub"
cat > "$T/src/metadata.json" <<'JSON'
{ "uuid": "install-test@workspace", "name": "Install test", "api-version": 1 }
JSON
echo "export function enable() {}" > "$T/src/extension.js"
echo "x" > "$T/src/sub/a.txt"
# clean
bsdtar -cf "$T/clean.zip" --format zip -C "$T/src" .
# the same tree plus a link pointing outside
ln -s /etc/hostname "$T/src/link"
bsdtar -cf "$T/symlink.zip" --format zip -C "$T/src" .
rm "$T/src/link"
# a member that climbs out (bsdtar keeps the .. when told to)
mkdir -p "$T/climb/inner"
echo "evil" > "$T/climb/escaped.txt"
cp "$T/src/metadata.json" "$T/climb/inner/"
( cd "$T/climb/inner" && bsdtar -cf "$T/dotdot.zip" --format zip -P metadata.json ../escaped.txt )
# thousands of empty members: under the byte cap, over the member cap
mkdir -p "$T/many"
cp "$T/src/metadata.json" "$T/many/"
( cd "$T/many" && seq 1 3000 | xargs -I{} touch "m{}" )
bsdtar -cf "$T/many.zip" --format zip -C "$T/many" .
# Roots whose uuids a registry must not take, with names outside the @workspace
# namespace so only the root scan can refuse them: a stand-in shell tree with
# one built-in, and a sound extra root. A world-writable extra root is one the
# bar ignores, so its uuid stays free.
for r in "$T/shell/workspace-bar/extensions/builtin-only@example" "$T/extra/extra-only@example" "$T/loose/loose-only@example"; do
    mkdir -p "$r"
    printf '{ "uuid": "%s", "name": "Root test", "api-version": 1 }' "$(basename "$r")" > "$r/metadata.json"
    echo "export function enable() {}" > "$r/extension.js"
done
chmod 755 "$T/shell" "$T/extra"
chmod 777 "$T/loose"
# The user's own install, with the user dir also listed as an extra root
# through an alias: the bar keeps it the user root, so it reserves nothing.
U="$T/data/workspace/bar/extensions/user-only@example"
mkdir -p "$U"
printf '{ "uuid": "user-only@example", "name": "Root test", "api-version": 1 }' > "$U/metadata.json"
echo "export function enable() {}" > "$U/extension.js"
ln -s "$T/data" "$T/data-alias"
# No config of the user's is read either: the registry list must come out empty.
unset WORKSPACE_EXTENSION_INDEX
WORKSPACE_ROOT="$T/shell" XDG_DATA_HOME="$T/data" \
    XDG_CONFIG_HOME="$T/config" WORKSPACE_CONFIG="$T/config/workspace/config.json" \
    WORKSPACE_EXTENSION_ROOTS="$T/extra:$T/loose:$T/data/workspace/bar/extensions:$T/data-alias/workspace/bar/extensions/" \
    gjs -m "$HERE/extensions-install.test.js" "$T"
