"""Exercise release selection against real Git histories without publishing."""

import importlib.util
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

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
        self.git('tag', '-am', 'release', 'v1.2.3')
        result = release_source.select('push', 'refs/tags/v1.2.3')
        self.assertEqual(result['tag'], 'v1.2.3')
        self.assertEqual(result['version'], 'v1.2.3')
        self.assertEqual(result['channel'], 'stable')

    def test_stable_accepts_older_main_commit(self):
        self.git('tag', 'v1.2.3')
        self.git('commit', '-qm', 'next', '--allow-empty')
        self.git('update-ref', 'refs/remotes/origin/main', 'HEAD')
        self.git('checkout', '-q', self.main)
        self.assertEqual(release_source.select('push', 'refs/tags/v1.2.3')['sha'], self.main)

    def test_stable_rejects_tag_moved_since_event(self):
        self.git('tag', 'v1.2.3')
        self.git('commit', '-qm', 'next', '--allow-empty')
        self.git('update-ref', 'refs/remotes/origin/main', 'HEAD')
        with self.assertRaisesRegex(ValueError, 'changed'):
            release_source.select('push', 'refs/tags/v1.2.3')

    def test_stable_rejects_unmerged_commit(self):
        self.git('checkout', '-qb', 'feature/test')
        self.git('commit', '-qm', 'unreviewed', '--allow-empty')
        with self.assertRaisesRegex(ValueError, 'commit on main'):
            release_source.select('push', 'refs/tags/v1.2.3')

    def test_rejects_other_events_and_malformed_versions(self):
        for event, ref in [('pull_request', 'refs/heads/develop'), ('push', 'refs/heads/develop'),
                           ('push', 'refs/tags/v1.2.3-rc1'), ('push', 'refs/tags/v1.2'),
                           ('push', 'refs/tags/v01.2.3'), ('push', 'refs/tags/v1.2.3\n')]:
            with self.subTest(event=event, ref=ref), self.assertRaises(ValueError):
                release_source.select(event, ref)


if __name__ == '__main__':
    unittest.main()
