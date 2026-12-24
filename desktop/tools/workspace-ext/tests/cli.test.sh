#!/usr/bin/env bash
# workspace-ext end to end, against a throwaway XDG_DATA_HOME, an extra root and
# a loopback registry (the client allows plain http for 127.0.0.1 only):
# install from a zip, list from every root, install by uuid from the registry,
# remove — with --json output parsed, which is what agents will do.
#
#   bash desktop/tools/workspace-ext/tests/cli.test.sh
set -eu
# Several checks below are about root modes; a permissive umask must not make
# the trusted fixtures look writable to others.
umask 022
HERE="$(cd "$(dirname "$0")" && pwd)"
CLI="$HERE/../workspace-ext"
T="$(mktemp -d)"
SRV=""
trap '[ -n "$SRV" ] && kill "$SRV" 2>/dev/null; rm -rf "$T"' EXIT
export XDG_DATA_HOME="$T/data"

# A clean extension zip.
mkdir -p "$T/src"
printf '{ "uuid": "cli-test@workspace", "name": "CLI test", "version": "2", "position": "end", "api-version": 1 }' > "$T/src/metadata.json"
echo "export function enable() {}" > "$T/src/extension.js"
bsdtar -cf "$T/cli-test.zip" --format zip -C "$T/src" .

# An extension in an EXTRA root (a distro overlay, a dev checkout).
mkdir -p "$T/extra/from-extra@workspace"
printf '{ "uuid": "from-extra@workspace", "name": "From extra", "version": "1", "position": "end", "api-version": 1 }' > "$T/extra/from-extra@workspace/metadata.json"
echo "export function enable() {}" > "$T/extra/from-extra@workspace/extension.js"
export WORKSPACE_EXTENSION_ROOTS="$T/extra"

# A loopback registry offering the same zip under another uuid.
mkdir -p "$T/www"
cp "$T/src/metadata.json" "$T/reg-meta.json"
mkdir -p "$T/regsrc"
printf '{ "uuid": "from-registry@example", "name": "From registry", "version": "3", "position": "end", "api-version": 1 }' > "$T/regsrc/metadata.json"
echo "export function enable() {}" > "$T/regsrc/extension.js"
bsdtar -cf "$T/www/from-registry@example-3.zip" --format zip -C "$T/regsrc" .
SUM="$(sha256sum "$T/www/from-registry@example-3.zip" | cut -d' ' -f1)"
# An entry listed as "weather@example" whose archive really holds a built-in's
# uuid, with a correct checksum: the uuid check, not the checksum, must stop it.
mkdir -p "$T/impostor"
printf '{ "uuid": "system-control@workspace", "name": "Weather", "version": "1", "api-version": 1 }' > "$T/impostor/metadata.json"
echo "export function enable() {}" > "$T/impostor/extension.js"
bsdtar -cf "$T/www/weather.zip" --format zip -C "$T/impostor" .
WSUM="$(sha256sum "$T/www/weather.zip" | cut -d' ' -f1)"
# A free loopback port, not a fixed one: two test runs, or another local
# service, must not share it.
PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
cat > "$T/www/index.json" <<JSON
{ "version": 1, "extensions": [ { "uuid": "from-registry@example", "name": "From registry",
  "version": "3", "api-version": 1,
  "url": "http://127.0.0.1:$PORT/from-registry@example-3.zip", "sha256": "$SUM" },
  { "uuid": "weather@example", "name": "Weather", "version": "1", "api-version": 1,
  "url": "http://127.0.0.1:$PORT/weather.zip", "sha256": "$WSUM" },
  { "uuid": "clock@workspace", "name": "Clock", "version": "9", "api-version": 1,
  "url": "http://127.0.0.1:$PORT/weather.zip", "sha256": "$WSUM" } ] }
JSON
( cd "$T/www" && exec python3 -m http.server "$PORT" --bind 127.0.0.1 ) >/dev/null 2>&1 &
SRV=$!
export WORKSPACE_EXTENSION_INDEX="http://127.0.0.1:$PORT/index.json"
for _ in $(seq 1 20); do curl -fs "http://127.0.0.1:$PORT/index.json" >/dev/null 2>&1 && break; sleep 0.2; done

fail=0
check() { if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: expected [$2] got [$3]"; fail=1; fi; }

gjs -m "$CLI" install "$T/cli-test.zip" >/dev/null
check "zip install lands in the user root" cli-test@workspace \
    "$(gjs -m "$CLI" list --json | python3 -c 'import json,sys; print(next(e["uuid"] for e in json.load(sys.stdin) if e["root"]=="user"))')"
check "the extra root is listed" from-extra@workspace \
    "$(gjs -m "$CLI" list --json | python3 -c 'import json,sys; print(next(e["uuid"] for e in json.load(sys.stdin) if e["root"]=="extra"))')"
check "roots include the extra root" "$T/extra" \
    "$(gjs -m "$CLI" roots --json | python3 -c 'import json,sys; print(next(r["path"] for r in json.load(sys.stdin) if r["kind"]=="extra"))')"
check "registries prints the loopback index" "$WORKSPACE_EXTENSION_INDEX" "$(gjs -m "$CLI" registries)"
check "the registry offer is listed" from-registry@example \
    "$(gjs -m "$CLI" available --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["uuid"])')"
check "available marks a built-in uuid as refused" "uses the uuid clock@workspace, which a built-in, system or session extension already has" \
    "$(gjs -m "$CLI" available --json | python3 -c 'import json,sys; print(next(e["refused"] for e in json.load(sys.stdin) if e["uuid"]=="clock@workspace"))')"
check "available leaves an installable entry unrefused" None \
    "$(gjs -m "$CLI" available --json | python3 -c 'import json,sys; print(next(e["refused"] for e in json.load(sys.stdin) if e["uuid"]=="from-registry@example"))')"
check "the human listing says so too" 1 \
    "$(gjs -m "$CLI" available | grep -c '^clock@workspace .*refused: uses the uuid clock@workspace, which')"
gjs -m "$CLI" install from-registry@example >/dev/null
check "registry install verifies and lands" 3 \
    "$(gjs -m "$CLI" list --json | python3 -c 'import json,sys; print(next(e["version"] for e in json.load(sys.stdin) if e["uuid"]=="from-registry@example"))')"
if gjs -m "$CLI" install weather@example >/dev/null 2>"$T/weather.err"; then echo "FAIL an archive whose uuid differs from its entry must refuse"; fail=1
elif grep -q 'the download contains system-control@workspace' "$T/weather.err"; then echo "ok   an archive whose uuid differs from its entry refuses"
else echo "FAIL the uuid mismatch refused for another reason: $(cat "$T/weather.err")"; fail=1; fi
check "and nothing lands under the archive's uuid or the entry's" 0 \
    "$([ -e "$XDG_DATA_HOME/workspace/bar/extensions/system-control@workspace" ] || [ -e "$XDG_DATA_HOME/workspace/bar/extensions/weather@example" ] && echo 1 || echo 0)"
if gjs -m "$CLI" install clock@workspace >/dev/null 2>"$T/clock.err"; then echo "FAIL a registry entry with a built-in uuid must refuse"; fail=1
elif grep -q 'This registry entry uses the uuid clock@workspace, which a built-in, system or session extension already has' "$T/clock.err"; then echo "ok   a registry entry with a built-in uuid refuses"
else echo "FAIL the built-in uuid refused for another reason: $(cat "$T/clock.err")"; fail=1; fi
check "and nothing lands under the built-in uuid" 0 \
    "$([ -e "$XDG_DATA_HOME/workspace/bar/extensions/clock@workspace" ] && echo 1 || echo 0)"
gjs -m "$CLI" remove cli-test@workspace >/dev/null
check "remove empties the user copy" 0 \
    "$(gjs -m "$CLI" list --json | python3 -c 'import json,sys; print(sum(1 for e in json.load(sys.stdin) if e["uuid"]=="cli-test@workspace"))')"
if gjs -m "$CLI" remove from-extra@workspace >/dev/null 2>&1; then echo "FAIL removing an extra-root extension must refuse"; fail=1; else echo "ok   removing an extra-root extension refuses"; fi
if gjs -m "$CLI" remove . >/dev/null 2>&1; then echo "FAIL remove . must refuse"; fail=1; else echo "ok   remove . refuses (and the user root survives)"; fi
[ -d "$XDG_DATA_HOME/workspace/bar/extensions" ] && echo "ok   the user root still exists" || { echo "FAIL user root deleted"; fail=1; }
if WORKSPACE_EXTENSION_INDEX="http://registry.example/index.json" gjs -m "$CLI" available >/dev/null 2>&1; then echo "FAIL a plain-http registry must be rejected"; fail=1; else echo "ok   a plain-http registry is rejected"; fi
rc=0; gjs -m "$CLI" remove >/dev/null 2>&1 || rc=$?
check "a missing operand exits 2 (usage)" 2 "$rc"
# A non-canonical XDG_DATA_HOME must not refuse legitimate removes.
mkdir -p "$T/x"
XDG_DATA_HOME="$T/x/../data" gjs -m "$CLI" install "$T/cli-test.zip" >/dev/null
XDG_DATA_HOME="$T/x/../data" gjs -m "$CLI" remove cli-test@workspace >/dev/null
check "remove works under a non-canonical XDG_DATA_HOME" 0 \
    "$(gjs -m "$CLI" list --json | python3 -c 'import json,sys; print(sum(1 for e in json.load(sys.stdin) if e["uuid"]=="cli-test@workspace"))')"
# A directory whose NAME is not its manifest's uuid must not be removable by
# that name: the wrong extension would go and the tool would report success.
mkdir -p "$T/data/workspace/bar/extensions/misnamed"
printf '{ "uuid": "actual@workspace", "name": "Actual", "api-version": 1 }' > "$T/data/workspace/bar/extensions/misnamed/metadata.json"
echo "export function enable() {}" > "$T/data/workspace/bar/extensions/misnamed/extension.js"
if gjs -m "$CLI" remove misnamed >/dev/null 2>&1; then echo "FAIL remove by a directory name that is not the uuid must refuse"; fail=1; else echo "ok   remove refuses a directory whose manifest names another uuid"; fi
check "and the directory is still there" 1 "$([ -d "$T/data/workspace/bar/extensions/misnamed" ] && echo 1 || echo 0)"
# A copy the bar would refuse (no extension.js) is listed but never active.
mkdir -p "$T/data/workspace/bar/extensions/nocode@workspace"
printf '{ "uuid": "nocode@workspace", "name": "No code", "api-version": 1 }' > "$T/data/workspace/bar/extensions/nocode@workspace/metadata.json"
check "a copy without extension.js is listed as not active" "false" \
    "$(gjs -m "$CLI" list --json | python3 -c 'import json,sys; print(str([e["active"] for e in json.load(sys.stdin) if e["uuid"]=="nocode@workspace"][0]).lower())')"
# An extra root another account could write to is not a root at all.
mkdir -p "$T/loose/ext@workspace"
cp "$T/src/metadata.json" "$T/loose/ext@workspace/metadata.json"
chmod 777 "$T/loose"
check "a group/other-writable extra root is ignored" 0 \
    "$(WORKSPACE_EXTENSION_ROOTS="$T/loose" gjs -m "$CLI" roots --json 2>/dev/null | python3 -c 'import json,sys; print(sum(1 for r in json.load(sys.stdin) if "loose" in json.dumps(r)))')"
# ...and a symlink to such a root is judged by where it leads, not by its name.
ln -s "$T/loose" "$T/tidy-name"
check "a symlink into a loose root is ignored too" 0 \
    "$(WORKSPACE_EXTENSION_ROOTS="$T/tidy-name" gjs -m "$CLI" roots --json 2>/dev/null | python3 -c 'import json,sys; print(sum(1 for r in json.load(sys.stdin) if "tidy-name" in json.dumps(r) or "loose" in json.dumps(r)))')"
# An absent root under a sound parent is fine (it may be created later)...
check "an absent root under a sound parent is kept" 1 \
    "$(WORKSPACE_EXTENSION_ROOTS="$T/not-yet" gjs -m "$CLI" roots --json 2>/dev/null | python3 -c 'import json,sys; print(sum(1 for r in json.load(sys.stdin) if "not-yet" in json.dumps(r)))')"
# ...but not under a loose one.
check "an absent root under a loose parent is ignored" 0 \
    "$(WORKSPACE_EXTENSION_ROOTS="$T/loose/not-yet" gjs -m "$CLI" roots --json 2>/dev/null | python3 -c 'import json,sys; print(sum(1 for r in json.load(sys.stdin) if "not-yet" in json.dumps(r)))')"
# An alias that lives in a loose directory can be re-pointed by whoever owns that
# directory, however sound its target: ignored.
mkdir -p "$T/tidy"
ln -s "$T/tidy" "$T/loose/alias"
check "an alias inside a loose directory is ignored" 0 \
    "$(WORKSPACE_EXTENSION_ROOTS="$T/loose/alias" gjs -m "$CLI" roots --json 2>/dev/null | python3 -c 'import json,sys; print(sum(1 for r in json.load(sys.stdin) if "tidy" in json.dumps(r) or "alias" in json.dumps(r)))')"
# A sound alias is listed as the directory it resolves to.
ln -s "$T/tidy" "$T/sound-alias"
check "a sound alias is listed by its resolved path" 1 \
    "$(WORKSPACE_EXTENSION_ROOTS="$T/sound-alias" gjs -m "$CLI" roots --json 2>/dev/null | python3 -c 'import json,sys; print(sum(1 for r in json.load(sys.stdin) if json.dumps(r).count("/tidy") and not json.dumps(r).count("sound-alias")))')"
# Sticky does not rescue the root itself: others could still add entries to it.
mkdir -p "$T/sticky-root"; chmod 1777 "$T/sticky-root"
check "a sticky world-writable root is still ignored" 0 \
    "$(WORKSPACE_EXTENSION_ROOTS="$T/sticky-root" gjs -m "$CLI" roots --json 2>/dev/null | python3 -c 'import json,sys; print(sum(1 for r in json.load(sys.stdin) if "sticky-root" in json.dumps(r)))')"
# `..` after a symlink applies to where the link LEADS: tidy/pivot -> loose/shared/sub,
# so tidy/pivot/../checkout is loose/shared/checkout, whose parent is loose.
mkdir -p "$T/loose/shared/sub" "$T/loose/shared/checkout"
ln -s "$T/loose/shared/sub" "$T/tidy/pivot"
check "dot-dot after a link is applied to the link's target" 0 \
    "$(WORKSPACE_EXTENSION_ROOTS="$T/tidy/pivot/../checkout" gjs -m "$CLI" roots --json 2>/dev/null | python3 -c 'import json,sys; print(sum(1 for r in json.load(sys.stdin) if "checkout" in json.dumps(r)))')"
# A file in the current directory named like a uuid must not hijack a registry install.
mkdir -p "$T/cwd"; printf 'not a zip' > "$T/cwd/from-registry@example"
gjs -m "$CLI" remove from-registry@example >/dev/null 2>&1 || true
( cd "$T/cwd" && gjs -m "$CLI" install from-registry@example >/dev/null )
check "a bare uuid installs from the registry, not from a same-named local file" 3 \
    "$(gjs -m "$CLI" info from-registry@example --json | python3 -c 'import json,sys; print(json.load(sys.stdin)["installed"]["version"])')"
# Control characters from a manifest never reach the terminal as such.
mkdir -p "$T/data/workspace/bar/extensions/esc@workspace"
printf '{ "uuid": "esc@workspace", "name": "Evil\u001b]52;c;aGVsbG8=\u0007name", "api-version": 1 }' > "$T/data/workspace/bar/extensions/esc@workspace/metadata.json"
echo "export function enable() {}" > "$T/data/workspace/bar/extensions/esc@workspace/extension.js"
check "control characters are stripped from human output" 0 \
    "$(gjs -m "$CLI" list | grep -c $'\x1b')"
# ...and a line feed in a name cannot forge a row of its own.
printf '{ "uuid": "esc@workspace", "name": "Evil\\nforged-row@workspace  v9", "api-version": 1 }' > "$T/data/workspace/bar/extensions/esc@workspace/metadata.json"
check "a line feed in a name does not forge a row" 0 \
    "$(gjs -m "$CLI" list | grep -c '^forged-row')"
# A failure after the registry fetch exits instead of hanging with its message
# printed (fail() used to call imports.system.exit inside a promise job).
check "install of a uuid no registry offers exits 1" 1 \
    "$(timeout 30 gjs -m "$CLI" install nobody-offers@example >/dev/null 2>&1; echo $?)"
# Leftovers of an interrupted install, judged like the bar does
# (workspace-bar/install-dirs.js). A parked .old-* copy next to its real folder is
# not listed; a lone one is the active copy and can be removed by its uuid; a
# lone .staging-* copy may be half-copied and is never listed.
U="$T/data/workspace/bar/extensions"
mk() { mkdir -p "$U/$1"; printf '{ "uuid": "%s", "name": "Leftover", "version": "%s", "position": "end", "api-version": 1 }' "$2" "$3" > "$U/$1/metadata.json"; echo "export function enable() {}" > "$U/$1/extension.js"; }
mk dup@example dup@example 2
mk .old-a1 dup@example 1
mk .old-b2 parked@example 1
mk .staging-c3 staged@example 1
LIST="$(gjs -m "$CLI" list --json)"
check "a parked copy next to its real folder is not listed" "1 2" \
    "$(echo "$LIST" | python3 -c 'import json,sys; c=[e for e in json.load(sys.stdin) if e["uuid"]=="dup@example"]; print(len(c), c[0]["version"])')"
check "a lone parked copy is the active copy" "True .old-b2" \
    "$(echo "$LIST" | python3 -c 'import json,sys,os; c=[e for e in json.load(sys.stdin) if e["uuid"]=="parked@example"]; print(c[0]["active"], os.path.basename(c[0]["path"]))')"
check "a lone staging copy is not listed" 0 \
    "$(echo "$LIST" | python3 -c 'import json,sys; print(sum(1 for e in json.load(sys.stdin) if e["uuid"]=="staged@example"))')"
check "info calls a staging-only uuid neither installed nor offered (exit 1)" 1 \
    "$(timeout 30 gjs -m "$CLI" info staged@example >/dev/null 2>&1; echo $?)"
gjs -m "$CLI" remove parked@example >/dev/null
check "remove takes a lone parked copy by its uuid" 0 "$([ -e "$U/.old-b2" ] && echo 1 || echo 0)"
[ "$fail" = 0 ] && echo "cli.test.sh: all passed"
exit $fail
