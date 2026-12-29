#!/usr/bin/env bash
# The PKGBUILD for a build service has to need the same packages as the one in git/, take the
# archive instead of the repository, and pass its own check for lines it does not know.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
echo source > "$WORK/workspace-v0.2.0-beta.1.tar.zst"
"$HERE/../arch/source-package.sh" 0.2.0-beta.1 "$WORK/out" "$WORK/workspace-v0.2.0-beta.1.tar.zst"

fields='for n in pkgdesc arch url license depends optdepends backup options install _crates; do declare -p $n; done; declare -f package | sed 1,3d'
diff <(bash -c "source '$HERE/../arch/git/PKGBUILD'; $fields" | grep -vE 'printf|date -u') <(bash -c "source '$WORK/out/PKGBUILD'; $fields")
# Both functions start in the folder of the archive.
[ "$(grep -c '^    cd workspace-v0.2.0-beta.1$' "$WORK/out/PKGBUILD")" = 2 ]
[ "$(env -i bash -c "source '$WORK/out/PKGBUILD'; compgen -A function" | sort | xargs)" = 'build package' ]
bash -c "set -e; source '$WORK/out/PKGBUILD'
    [ \"\$pkgname \$pkgver\" = 'workspace-desktop 0.2.0beta.1' ]
    [ \"\${makedepends[*]}\" = 'cargo clang pkgconf' ]
    [ \"\${source[*]}\" = workspace-v0.2.0-beta.1.tar.zst ]
    cd '$WORK' && echo \"\${sha256sums[0]}  \${source[0]}\" | sha256sum -c --quiet -"
cmp "$HERE/../arch/git/workspace-desktop.install" "$WORK/out/workspace-desktop.install"
echo 'arch-source-package: ok'
