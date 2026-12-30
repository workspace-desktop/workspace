#!/usr/bin/env python3
"""Puts store paths in the place of /usr and /bin in the sources, before the build.

    paths.py replace TABLE ROOT [--partial]
    paths.py check TABLE ROOT

TABLE is the JSON form of paths.nix. `replace` fails when an entry matches nothing, so
the table cannot go stale. --partial skips this, for a build that has only some of the
sources. `check` fails when code that ships still names a path outside the store that
the table does not allow. Comments and tests do not count.
"""

import json
import os
from pathlib import Path
import re
import sys

SKIP = {"tests", "docs", "examples", "target", "live-reflex/examples"}
# Start scripts of a home install and tools for developers. stage.sh leaves them out.
UNSHIPPED = re.compile(
    r"desktop/(session/(install-|workspace-checkout|workspace-update|workspace-systemd\.desktop|archive-commit)"
    r"|vm-|demo-|dev-supervisor|stall-probe|test-client|session/lib/dev-app-pids|workspace-theme/tools/)"
)
KINDS = {".rs", ".js", ".py", ".sh", ".service", ".socket", ".path", ".timer", ".target",
         ".policy", ".desktop", ".conf", ".in", ".portal", ".json", ""}
# After `:-` stands the usual value of a shell variable.
BEFORE = r"(?:(?<=:-)|(?<![A-Za-z0-9_.~}*)\]\\-]))"
# gjs without its folder comes out of $PATH.
BARE = re.compile(r"""(?:exec |JIT=1 |timeout \d+ )gjs(?= -m)|(?:=|command -v )gjs(?![\w./-])|(?<=["'])gjs(?=["'] *[,)])""")
# pkexec starts these with a $PATH that has nothing on NixOS.
AS_ROOT = re.compile(r"/src/bin/(ctl|workspace-tmp)\.rs$")
BARE_AS_ROOT = re.compile(r'''Command::new\("([^"/]+)"''')
STORE = re.compile(r"/nix/store/[a-z0-9]{32}-[^\s:\"'`,;)]*")
OUTSIDE = re.compile(BEFORE + r"/(?:usr|bin|sbin|lib|lib64|opt)(?![A-Za-z0-9_-])[^\s\"'`<>;,)|\\]*")


def sources(root):
    for top in ("desktop", "packaging"):
        for file in sorted((root / top).rglob("*")):
            rel = file.relative_to(root)
            if file.is_symlink() or not file.is_file() or file.suffix not in KINDS:
                continue
            if SKIP & set(rel.parts) or UNSHIPPED.match(str(rel)) or file.name == "Cargo.lock":
                continue
            # Of packaging/ only these two go into the package.
            if top == "packaging" and str(rel) not in ("packaging/workspace.desktop", "packaging/resolver-off.sh"):
                continue
            try:
                yield str(rel), file, file.read_text()
            except UnicodeDecodeError:
                continue


def blank(text):
    return re.sub(r"[^\n]", " ", text)


def strip_code(text, rust):
    """`text` without comments. Strings stay, line numbers too."""
    out, i, last = [], 0, "("
    while i < len(text):
        c = text[i]
        two = text[i:i + 2]
        if two == "//" or two == "/*":
            end = text.find("\n" if two == "//" else "*/", i)
            end = len(text) if end < 0 else end + (0 if two == "//" else 2)
            out.append(blank(text[i:end]))
            i = end
            continue
        match = None
        if rust and c in "rb":
            match = re.compile(r'b?r(#*)"(?s:.*?)"\1').match(text, i)
            if match and i and (text[i - 1].isalnum() or text[i - 1] == "_"):
                match = None
        if rust and c == "'":
            match = re.compile(r"'(?:\\.[^']*|[^'\\])'").match(text, i)
        elif not match and (c == '"' or (not rust and c in "'`")):
            match = re.compile(rf"{c}(?:\\(?s:.)|[^{c}\\])*{c}").match(text, i)
        elif not match and not rust and c == "/" and last in "(,=:[!&|?{};\n>+":
            match = re.compile(r"/(?:\\.|\[(?:\\.|[^\]\\\n])*\]|[^/\\\[\n])+/").match(text, i)
        if match:
            out.append(match.group())
            i, last = match.end(), "x"
            continue
        out.append(c)
        if not c.isspace():
            last = c
        i += 1
    return "".join(out)


def strip_tests(text):
    """Rust without items under #[cfg(test)] or #[test]."""
    # Braces in strings would end an item early, so they are looked up in a copy.
    plain = re.sub(r'b?r(#*)"(?s:.*?)"\1|"(?:\\(?s:.)|[^"\\])*"|\'(?:\\.[^\']*|[^\'\\])\'',
                   lambda m: re.sub(r"[^\n]", "_", m.group()), text)
    for mark in reversed(list(re.finditer(r"#\[(?:cfg\((?:test|all\(test)|test\]|ignore)", plain))):
        at, depth = mark.start(), 0
        while at < len(plain):
            if plain[at] in "{[(":
                depth += 1
            elif plain[at] in "}])":
                depth -= 1
                if depth == 0 and plain[at] == "}":
                    break
            elif plain[at] == ";" and depth == 0:
                break
            at += 1
        text = text[:mark.start()] + blank(text[mark.start():at + 1]) + text[at + 1:]
        plain = plain[:mark.start()] + blank(plain[mark.start():at + 1]) + plain[at + 1:]
    return text


def shipped(name, text):
    if name.endswith(".rs"):
        # A file of tests is a module of its own behind #[cfg(test)].
        return "" if re.search(r"(^|[/_])tests?\.rs$|/regression\.rs$", name) else strip_tests(strip_code(text, True))
    if name.endswith(".js") or text.startswith("#!/usr/bin/env -S gjs"):
        # The build gives the scripts that start by themselves another first line.
        return strip_code(re.sub(r"\A#!.*", "", text), False)
    if name.endswith((".policy", ".conf")):
        text = re.sub(r"<!--(?s:.*?)-->", lambda m: blank(m.group()), text)
    return re.sub(r"(?m)^\s*#.*$", "", text) if not name.endswith(".json") else text


def replace(table, root, partial):
    paths = table["paths"]
    each = re.compile(BEFORE + "(" + "|".join(
        re.escape(p) for p in sorted(paths, key=len, reverse=True)) + r")(?![A-Za-z0-9_-]|\.[A-Za-z0-9])")
    used = set()
    # What this build makes itself is not there yet.
    own = os.environ.get("out", "@out@")
    told = "\n".join([*paths.values(), *(new for each in [*table["files"].values(), table["words"]] for _, new in each)])
    missing = [f"{to}: the table names it, but it is not there" for to in sorted(set(STORE.findall(told)))
               if not to.startswith(own) and not Path(to).exists()]
    for name, file, text in sources(root):
        new = text
        for old, to in table["files"].get(name, []):
            if old not in new:
                missing.append(f"{name}: {old!r} is not there any more")
            new = new.replace(old, to)

        def put(match):
            used.add(match[1])
            return paths[match[1]]

        new = each.sub(put, new)
        for old, to in table["words"]:
            new = new.replace(old, to)
        if new != text:
            file.write_text(new)
    if not partial:
        names = {name for name, _, _ in sources(root)}
        missing += [f"{name}: there is no such file" for name in table["files"] if name not in names]
        missing += [f"{path}: nothing names it any more" for path in paths if path not in used]
    return missing


def check(table, root):
    allowed, used, left = table["allow"], set(), []
    for name, _, text in sources(root):
        for number, line in enumerate(shipped(name, text).split("\n"), 1):
            as_root = BARE_AS_ROOT.findall(line) if AS_ROOT.search(name) else []
            for found in OUTSIDE.findall(line) + BARE.findall(line) + as_root:
                hit = next((a for a in allowed if re.fullmatch(a["path"], found)
                            and re.search(a.get("file", ""), name)), None)
                if hit:
                    used.add(hit["path"])
                else:
                    left.append(f"{name}:{number}: {found}")
    return left + [f"{a['path']}: allowed, but nothing names it" for a in allowed if a["path"] not in used]


def main():
    mode, table, root = sys.argv[1:4]
    table = json.loads(Path(table).read_text())
    problems = check(table, Path(root)) if mode == "check" else replace(table, Path(root), "--partial" in sys.argv)
    if problems:
        print("\n".join(problems), file=sys.stderr)
        sys.exit("paths.py: NixOS has nothing in /usr. Give each path above its place in packaging/nix/paths.nix.")


if __name__ == "__main__":
    main()
