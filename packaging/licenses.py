#!/usr/bin/env python3
"""Writes LICENSES.md: the credits from desktop/workspace-settings/credits.json, then the
licence texts of every Rust package in the programs Workspace ships.

    packaging/licenses.py [--check]

--check writes nothing and exits 1 when LICENSES.md is out of date. A font or
sound in the repository that credits.json does not name is an error. Its `own`
list holds the folders with sounds made for Workspace.
"""
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / 'LICENSES.md'
CREDITS = 'desktop/workspace-settings/credits.json'
PROGRAMS = ['workspace-core', 'workspace-voice', 'workspace-scratch', 'workspace-storage', 'workspace-usage', 'workspace-picker', 'workspace-resolver']
TARGETS = ['x86_64-unknown-linux-gnu', 'aarch64-unknown-linux-gnu']
MEDIA = re.compile(r'\.(ttf|otf|woff2?|ogg|oga|opus|wav|flac|mp3)$', re.I)
LICENSE_FILE = re.compile(r'(licen[sc]e|copying|copyright|notice|unlicense)', re.I)
COPYRIGHT = re.compile(r'\s*(copyright\b(?! notice)|\(c\)|©)', re.I)

DEEDS = {'CC-BY-4.0': 'https://creativecommons.org/licenses/by/4.0/',
         'CC0-1.0': 'https://creativecommons.org/publicdomain/zero/1.0/'}

MIT = (ROOT / 'packaging/licenses/MIT.txt').read_text().strip()
APACHE = (ROOT / 'packaging/licenses/Apache-2.0.txt').read_text().strip()


# Packages without a licence text and without authors, with the holders their
# repository names.
HOLDERS = {'harfrust': ['HarfBuzz developers', '2020 Yevhenii Reizner']}


def fenced(text):
    fence = '`' * max(3, 1 + max(map(len, re.findall('`+', text)), default=0))
    return f'{fence}\n{text.strip()}\n{fence}\n'


def credits():
    doc = json.loads((ROOT / CREDITS).read_text())
    groups, own = doc['groups'], tuple(doc['own'])
    named = {f for g in groups for i in g['items'] for f in i.get('files', [])}
    tracked = subprocess.run(['git', 'ls-files', '-co', '--exclude-standard'], cwd=ROOT,
                             check=True, capture_output=True, text=True).stdout.splitlines()
    media = {f for f in tracked if MEDIA.search(f) and not f.startswith(own) and (ROOT / f).exists()}
    if media != named:
        sys.exit(f'licenses: {CREDITS} and the fonts and sounds in the repository differ: '
                 + ', '.join(sorted(media ^ named)))
    out = []
    for group in groups:
        out.append(f"## {group['title']}\n")
        if 'description' in group:
            out.append(group['description'] + '\n')
        for item in group['items']:
            out.append(f"### {item['name']} ({item['license']})\n")
            out.append(f"By {item['by']}. {item['use']}. <{item['url']}>\n")
            if item['license'] in DEEDS:
                out.append(f"Licence: <{DEEDS[item['license']]}>\n")
            if 'note' in item:
                out.append(item['note'] + '\n')
            if 'text' in item:
                out.append(fenced((ROOT / item['text']).read_text()))
            elif 'copyright' in item:
                out.append(fenced(f"{item['copyright']}\n\n{MIT}"))
    return out


def packages():
    """Every package from a registry that ends up in a program, on either CPU."""
    found = {}
    for program in PROGRAMS:
        for target in TARGETS:
            meta = json.loads(subprocess.run(
                ['cargo', 'metadata', '--locked', '--format-version', '1', '--filter-platform', target,
                 '--manifest-path', str(ROOT / 'desktop' / program / 'Cargo.toml')],
                check=True, stdout=subprocess.PIPE).stdout)
            # The metadata also names optional packages that no feature turns on. The tree has none.
            tree = subprocess.run(
                ['cargo', 'tree', '--locked', '--edges', 'normal', '--prefix', 'none', '--format', '{p}',
                 '--target', target, '--manifest-path', str(ROOT / 'desktop' / program / 'Cargo.toml')],
                check=True, stdout=subprocess.PIPE, text=True).stdout
            used = {tuple(line.split()[:2]) for line in tree.splitlines()}
            by_id = {p['id']: p for p in meta['packages']}
            nodes = {n['id']: n for n in meta['resolve']['nodes']}
            todo, seen = [meta['resolve']['root']], set()
            while todo:
                node = todo.pop()
                if node in seen:
                    continue
                seen.add(node)
                todo += [d['pkg'] for d in nodes[node]['deps']
                         if any(k['kind'] is None for k in d['dep_kinds'])]
                package = by_id[node]
                if package['source'] and (package['name'], f"v{package['version']}") in used:
                    found[(package['name'], package['version'])] = package
    return [found[key] for key in sorted(found)]


def texts(package):
    """The licence texts to reproduce. MIT is enough where a package offers it."""
    license = package['license'] or ''
    folder = Path(package['manifest_path']).parent
    found = sorted(p for p in folder.rglob('*') if p.is_file() and LICENSE_FILE.match(p.name))
    names = [p for p in found if p.parent == folder]
    declared = package['license_file'] and folder / package['license_file']
    if declared and declared not in names:
        names.append(declared)
    if ' AND ' not in license and re.search(r'\bMIT\b', license):
        names = [p for p in names if 'mit' in p.name.lower()] or names
    # Code from elsewhere has its own text beside it. Fonts for tests don't ship.
    names += [p for p in found if p.parent != folder and p not in names
              and p.relative_to(folder).parts[0] != 'tests']
    if names:
        return [p.read_text(errors='replace').strip() for p in names]
    holders = HOLDERS.get(package['name']) or [
        ', '.join(re.sub(r'\s*<.*?>', '', a) for a in package['authors'])]
    if 'MIT' in license and all(holders):
        return ['\n'.join(f'Copyright (c) {h}' for h in holders) + f'\n\n{MIT}']
    if license == 'Apache-2.0':
        return [APACHE]
    sys.exit(f"licenses: {package['name']} {package['version']} ({license}) has no licence text. "
             'Add its holders to HOLDERS.')


def split(text):
    """A text as its copyright lines and the rest."""
    head, rest = [], []
    for number, line in enumerate(text.splitlines()):
        (head if number < 15 and COPYRIGHT.match(line) else rest).append(line.strip())
    return head, '\n'.join(rest).strip()


def rust():
    groups = {}
    found = packages()
    for package in found:
        for text in texts(package):
            head, body = split(text)
            key = re.sub(r'\W+', ' ', body).strip().lower()
            key = re.sub(r'^(the )?mit license( mit)? ', '', key)
            uses = groups.setdefault(key, (body, []))[1]
            line = f"- {package['name']} {package['version']} ({package['license']})"
            uses.append(line + (f": {' '.join(' '.join(head).split())}" if head else ''))
    out = ['## Rust packages\n',
           f'The programs contain {len(found)} packages from crates.io. Each text below stands under '
           'the packages it belongs to. Where a package offers a choice, Workspace uses it under the '
           'MIT licence. `deny.toml` lists the licences Workspace accepts.\n']
    for body, uses in sorted(groups.values(), key=lambda g: (-len(g[1]), g[1])):
        out += ['\n'.join(dict.fromkeys(uses)) + '\n', fenced(body)]
    return out


def main():
    text = '\n'.join([
        '# Licences and credits\n',
        'Workspace is licensed under the GNU General Public License, version 3. See `LICENSE`. '
        'It contains work by other people under the licences below.\n',
        f'<!-- Written by packaging/licenses.py. Edit {CREDITS} instead. -->\n',
        *credits(), *rust()])
    if '--check' in sys.argv[1:]:
        if not OUT.exists() or OUT.read_text() != text:
            sys.exit('licenses: LICENSES.md is out of date. Run packaging/licenses.py')
    else:
        OUT.write_text(text)


if __name__ == '__main__':
    main()
