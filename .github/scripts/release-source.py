#!/usr/bin/env python3
"""Select a release channel from the event and validate the checked-out commit."""

import datetime
import os
import re
import subprocess


def git(*args):
    return subprocess.check_output(['git', *args], text=True).strip()


def select(event, ref, force=False):
    sha = git('rev-parse', 'HEAD^{commit}')
    tag_oid = ''
    date = datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%d')
    if event in ('schedule', 'workflow_dispatch') and ref == 'refs/heads/develop':
        channel = 'nightly'
        tag = 'nightly'
        version = f'nightly-{date}-{sha[:10]}'
        previous = subprocess.run(
            ['git', 'rev-parse', '--verify', 'refs/tags/nightly^{commit}'],
            text=True, capture_output=True, check=False,
        )
        build = force or previous.returncode != 0 or previous.stdout.strip() != sha
    elif event == 'push' and ref == 'refs/heads/preview':
        channel = 'preview'
        tag = f'preview-{sha}'
        version = f'preview-{date}-{sha[:10]}'
        build = True
    elif event == 'push' and re.fullmatch(r'refs/tags/v[1-9][0-9]*(\.[1-9][0-9]*)?(-(alpha|beta|rc)(\.([2-9]|[1-9][0-9]+))?)?', ref):
        if subprocess.run(['git', 'merge-base', '--is-ancestor', sha, 'refs/remotes/origin/main'], check=False).returncode != 0:
            raise ValueError('Release tags must point to a commit on main')
        if git('rev-parse', f'{ref}^{{commit}}') != sha:
            raise ValueError('The release tag changed after this run was queued')
        tag_oid = git('rev-parse', ref)
        channel = 'stable'
        tag = ref.removeprefix('refs/tags/')
        version = tag
        build = True
    else:
        raise ValueError('Use develop for manual nightlies, preview pushes, or tags on main like v1-alpha, v1-alpha.2, v1-beta, v1-rc, v1 and v1.1-alpha')
    # What people read: "1 Alpha 2" for v1-alpha.2.
    stages = {'alpha': 'Alpha', 'beta': 'Beta', 'rc': 'Release Candidate'}
    name = re.sub(r'-(alpha|beta|rc)\.?', lambda m: f' {stages[m[1]]} ', version[1:]).strip() if channel == 'stable' else version
    return {'sha': sha, 'channel': channel, 'tag': tag, 'version': version, 'name': name, 'build': str(build).lower(), 'tag_oid': tag_oid}


if __name__ == '__main__':
    result = select(os.environ['GITHUB_EVENT_NAME'], os.environ['GITHUB_REF'], os.environ.get('FORCE') == 'true')
    with open(os.environ['GITHUB_OUTPUT'], 'a', encoding='utf-8') as output:
        for key, value in result.items():
            print(f'{key}={value}', file=output)
