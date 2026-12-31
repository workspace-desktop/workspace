"""Exercise release selection against real Git histories without publishing."""

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

import yaml

SPEC = importlib.util.spec_from_file_location('release_source', Path(__file__).resolve().parents[1] / 'release-source.py')
release_source = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(release_source)


class ReleaseSourceTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.previous = os.getcwd()
        os.chdir(self.temp.name)
        self.addCleanup(self.temp.cleanup)
        self.addCleanup(os.chdir, self.previous)
        self.git('init', '-q', '-b', 'main')
        self.git('config', 'user.name', 'Test')
        self.git('config', 'user.email', 'test@example.invalid')
        self.git('commit', '-qm', 'base', '--allow-empty')
        self.main = self.git('rev-parse', 'HEAD')
        self.git('update-ref', 'refs/remotes/origin/main', self.main)

    def git(self, *args):
        return subprocess.check_output(['git', *args], text=True, stderr=subprocess.PIPE).strip()

    def test_first_nightly_builds_exact_commit(self):
        result = release_source.select('schedule', 'refs/heads/develop')
        self.assertEqual(result['sha'], self.main)
        self.assertEqual(result['channel'], 'nightly')
        self.assertEqual(result['tag'], 'nightly')
        self.assertEqual(result['build'], 'true')

    def test_unchanged_nightly_skips_unless_forced(self):
        self.git('tag', '-am', 'nightly', 'nightly')
        self.assertEqual(release_source.select('schedule', 'refs/heads/develop')['build'], 'false')
        self.assertEqual(release_source.select('workflow_dispatch', 'refs/heads/develop', True)['build'], 'true')

    def test_changed_nightly_builds(self):
        self.git('tag', 'nightly')
        self.git('commit', '-qm', 'next', '--allow-empty')
        self.assertEqual(release_source.select('schedule', 'refs/heads/develop')['build'], 'true')

    def test_manual_nightly_rejects_other_branches(self):
        for ref in ('refs/heads/main', 'refs/heads/preview', 'refs/heads/feature/test'):
            with self.subTest(ref=ref), self.assertRaises(ValueError):
                release_source.select('workflow_dispatch', ref)

    def test_preview_tag_identifies_full_commit(self):
        result = release_source.select('push', 'refs/heads/preview')
        self.assertEqual(result['tag'], f'preview-{self.main}')
        self.assertEqual(result['channel'], 'preview')
        self.assertEqual(result['build'], 'true')

    def test_stable_accepts_commit_on_main(self):
        self.git('tag', '-am', 'release', 'v1.2')
        result = release_source.select('push', 'refs/tags/v1.2')
        self.assertEqual(result['tag'], 'v1.2')
        self.assertEqual((result['version'], result['name']), ('v1.2', '1.2'))
        self.assertEqual(result['channel'], 'stable')

    def test_versions_before_a_release_follow_the_same_rules(self):
        for tag, name in (('v1-alpha', '1 Alpha'), ('v1-alpha.2', '1 Alpha 2'), ('v12-beta.10', '12 Beta 10')):
            with self.subTest(tag=tag):
                self.git('tag', tag, self.main)
                result = release_source.select('push', f'refs/tags/{tag}')
                self.assertEqual((result['tag'], result['version'], result['name'], result['channel']), (tag, tag, name, 'stable'))
        self.git('checkout', '-qb', 'feature/test')
        self.git('commit', '-qm', 'unreviewed', '--allow-empty')
        self.git('tag', 'v2-alpha')
        with self.assertRaisesRegex(ValueError, 'commit on main'):
            release_source.select('push', 'refs/tags/v2-alpha')

    def test_stable_accepts_older_main_commit(self):
        self.git('tag', 'v1.2')
        self.git('commit', '-qm', 'next', '--allow-empty')
        self.git('update-ref', 'refs/remotes/origin/main', 'HEAD')
        self.git('checkout', '-q', self.main)
        self.assertEqual(release_source.select('push', 'refs/tags/v1.2')['sha'], self.main)

    def test_stable_rejects_tag_moved_since_event(self):
        self.git('tag', 'v1.2')
        self.git('commit', '-qm', 'next', '--allow-empty')
        self.git('update-ref', 'refs/remotes/origin/main', 'HEAD')
        with self.assertRaisesRegex(ValueError, 'changed'):
            release_source.select('push', 'refs/tags/v1.2')

    def test_stable_rejects_unmerged_commit(self):
        self.git('checkout', '-qb', 'feature/test')
        self.git('commit', '-qm', 'unreviewed', '--allow-empty')
        with self.assertRaisesRegex(ValueError, 'commit on main'):
            release_source.select('push', 'refs/tags/v1.2')

    def test_rejects_other_events_and_malformed_versions(self):
        for event, ref in [('pull_request', 'refs/heads/develop'), ('push', 'refs/heads/develop')] + [
                ('push', f'refs/tags/{tag}') for tag in ('v1.2.3', 'v0', 'v01', 'v1.0', 'v1.01', 'v1.1-alpha', 'v1-rc', 'v1-gamma', 'v1-alpha1',
                                                         'v1-alpha.0', 'v1-alpha.1', 'v1-alpha.02', 'v1-alpha.2.1', 'v1-alpha\n', 'v1\n', '1')]:
            with self.subTest(event=event, ref=ref), self.assertRaises(ValueError):
                release_source.select(event, ref)


class WorkflowCommandTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        repo = Path(__file__).resolve().parents[3]
        ci = yaml.safe_load((repo / '.github/workflows/ci.yml').read_text())
        release = yaml.safe_load((repo / '.github/workflows/nightly.yml').read_text())
        cls.ci_jobs = ci['jobs']
        target = yaml.safe_load((repo / '.github/workflows/pr-target.yml').read_text())
        cls.target_script = target['jobs']['pr-target']['steps'][0]['run']
        cls.publish_script = release['jobs']['publish']['steps'][-1]['run']

    def test_all_ci_checkouts_use_selected_release_source(self):
        checkouts = [(job, step) for job, config in self.ci_jobs.items()
                     for step in config.get('steps', [])
                     if step.get('uses', '').startswith('actions/checkout@')]
        self.assertTrue(checkouts)
        for job, step in checkouts:
            with self.subTest(job=job):
                self.assertEqual(step.get('with', {}).get('ref'),
                                 '${{ inputs.source_sha || github.sha }}')

    def test_planned_jobs_run_without_a_plan_and_save_last(self):
        # A skipped required check passes, so a job must run when the plan job failed.
        select = next(step for step in self.ci_jobs['plan']['steps']
                      if step.get('uses', '').startswith('useblacksmith/select@'))
        planned = yaml.safe_load(select['with']['jobs'])
        needing = {job for job, config in self.ci_jobs.items() if config.get('needs') == 'plan'}
        self.assertEqual(set(planned), needing)
        for job in planned:
            with self.subTest(job=job):
                config = self.ci_jobs[job]
                self.assertEqual(config.get('if'), "${{ !cancelled() && !contains(fromJSON("
                                 f"needs.plan.outputs.skip || '[]'), '{job}') }}}}")
                self.assertTrue(planned[job])
                last = config['steps'][-1]
                self.assertTrue(last.get('uses', '').startswith('useblacksmith/select@'))
                self.assertEqual(last.get('with'), {'mode': 'save',
                                                    'plan': '${{ needs.plan.outputs.plan }}'})

    def test_pr_target_commands(self):
        cases = [
            ('develop', 'feature/test', 'outside/fork', 0),
            ('preview', 'release/0.1', 'example/repo', 0),
            ('preview', 'develop', 'example/repo', 1),
            ('main', 'preview', 'example/repo', 0),
            ('main', 'feature/test', 'example/repo', 1),
            ('preview', 'release/0.1', 'outside/fork', 1),
            ('main', 'preview', 'outside/fork', 1),
            ('main', 'develop', 'example/repo', 1),
        ]
        for base, head, head_repo, expected in cases:
            with self.subTest(base=base, head=head, head_repo=head_repo):
                env = {'PATH': os.defpath, 'BASE': base, 'HEAD': head,
                       'HEAD_REPO': head_repo, 'REPO': 'example/repo'}
                result = subprocess.run(['bash', '-c', self.target_script], env=env,
                                        capture_output=True, text=True, check=False)
                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)

    def test_publication_commands_and_moved_tag(self):
        # Run the actual workflow shell with a fake gh; no token or network access.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'bin').mkdir()
            (root / 'dist').mkdir()
            for name in ['archive.tar.zst', 'archive.tar.zst.sha256', 'notes.md']:
                (root / 'dist' / name).touch()
            gh = root / 'bin/gh'
            gh.write_text("#!/usr/bin/python3\nimport os, sys, json\n"
                          "with open(os.environ['CALLS'], 'a') as f: "
                          "f.write(json.dumps(sys.argv[1:]) + '\\n')\n"
                          "if sys.argv[1] == 'api':\n"
                          "    if '/contents/' in sys.argv[2]:\n"
                          "        key = 'NOW' if sys.argv[2].endswith('=develop') else 'BUILT'\n"
                          "    else:\n"
                          "        key = 'MAIN_STATUS' if '/compare/' in sys.argv[2] else 'REMOTE_TAG'\n"
                          "    print(os.environ[key])\n"
                          "if sys.argv[1:3] == ['release', 'create'] and os.environ.get('EXISTING_RELEASE'):\n"
                          "    sys.exit(1)\n")
            gh.chmod(0o755)
            for channel, tag in [('nightly', 'nightly'), ('preview', 'preview'),
                                 ('stable', 'v1.2'), ('stable', 'v1-alpha')]:
                with self.subTest(channel=channel, tag=tag):
                    calls = root / 'calls'
                    calls.write_text('')
                    env = {'PATH': f'{root}/bin:{os.defpath}', 'CALLS': str(calls),
                           'GH_REPO': 'example/repo', 'CHANNEL': channel,
                           'TAG': tag,
                           'NAME': 'test', 'SHA': 'a' * 40, 'BUILT': 'd' * 40, 'NOW': 'd' * 40,
                           'TAG_OID': 'b' * 40, 'REMOTE_TAG': 'b' * 40, 'MAIN_STATUS': 'identical'}
                    result = subprocess.run(['bash', '-c', self.publish_script], cwd=root,
                                            env=env, capture_output=True, text=True, check=False)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    commands = [json.loads(line) for line in calls.read_text().splitlines()]
                    create = next(command for command in commands if command[:2] == ['release', 'create'])
                    self.assertEqual('--verify-tag' in create, channel == 'stable')
                    self.assertEqual('--target' in create, channel != 'stable')
                    self.assertEqual('--prerelease' in create, tag != 'v1.2')
                    self.assertEqual('--latest=false' in create, tag != 'v1.2')
                    self.assertEqual(create[-2:], ['dist/archive.tar.zst', 'dist/archive.tar.zst.sha256'])
                    if channel == 'nightly':
                        for built in ['e' * 40, '']:
                            with self.subTest(built=built):
                                calls.write_text('')
                                result = subprocess.run(['bash', '-c', self.publish_script], cwd=root,
                                                        env=env | {'BUILT': built}, capture_output=True,
                                                        text=True, check=False)
                                self.assertNotEqual(result.returncode, 0)
                                self.assertFalse(any(json.loads(line)[0] == 'release'
                                                     for line in calls.read_text().splitlines()))
                    if channel == 'stable':
                        calls.write_text('')
                        env['REMOTE_TAG'] = 'c' * 40
                        result = subprocess.run(['bash', '-c', self.publish_script], cwd=root,
                                                env=env, capture_output=True, text=True, check=False)
                        self.assertNotEqual(result.returncode, 0)
                        self.assertFalse(any(json.loads(line)[:2] == ['release', 'create']
                                             for line in calls.read_text().splitlines()))
                        env['REMOTE_TAG'] = 'b' * 40
                        for status, expected in [('ahead', 0), ('behind', 1), ('diverged', 1), ('unknown', 1)]:
                            with self.subTest(main_status=status):
                                calls.write_text('')
                                env['MAIN_STATUS'] = status
                                result = subprocess.run(['bash', '-c', self.publish_script], cwd=root,
                                                        env=env, capture_output=True, text=True, check=False)
                                self.assertEqual(result.returncode, expected, result.stdout + result.stderr)
                                if expected:
                                    self.assertFalse(any(json.loads(line)[:2] == ['release', 'create']
                                                         for line in calls.read_text().splitlines()))
                        env['MAIN_STATUS'] = 'identical'
                    if channel in ('preview', 'stable'):
                        calls.write_text('')
                        env['EXISTING_RELEASE'] = '1'
                        result = subprocess.run(['bash', '-c', self.publish_script], cwd=root,
                                                env=env, capture_output=True, text=True, check=False)
                        self.assertNotEqual(result.returncode, 0)
                        commands = [json.loads(line) for line in calls.read_text().splitlines()]
                        self.assertFalse(any(command[:2] in (['release', 'edit'], ['release', 'delete'],
                                                            ['release', 'upload']) for command in commands))


if __name__ == '__main__':
    unittest.main()
