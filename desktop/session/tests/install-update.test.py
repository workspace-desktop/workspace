#!/usr/bin/env python3
"""Exercise installer/updater behavior without root, real services, or Rust builds."""
import hashlib
import json
import os
import pty
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import unittest

REPO = Path(__file__).resolve().parents[3]

# These commands see a temporary home and redirect system destinations into a
# fixture directory. No sudo or systemctl invocation reaches the host.
COMMAND = r'''#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys
name = pathlib.Path(sys.argv[0]).name
args = sys.argv[1:]
root = pathlib.Path(os.environ['FIXTURE_ROOT'])
def mapped(arg):
    return str(root / 'system' / arg.lstrip('/')) if arg.startswith(('/usr/', '/etc/')) else arg
def real(name, args):
    return subprocess.call(['/usr/bin/' + name, *args])
if name == 'sudo':
    with (root / 'calls').open('a') as f: f.write('sudo ' + ' '.join(args) + '\n')
    if args == ['-n', 'true']:
        sys.exit(1 if os.environ.get('DENY_SUDO') == '1' else 0)
    if os.environ.get('DENY_SUDO') == '1': sys.exit(99)
    if args[0] == 'install':
        clean = []; i = 1
        while i < len(args):
            if args[i] in ('-o', '-g'): i += 2; continue
            clean.append(mapped(args[i])); i += 1
        result = real('install', clean)
        if result == 0:
            owners_path = root / 'owners.json'
            owners = json.loads(owners_path.read_text()) if owners_path.exists() else {}
            owners[args[-1]] = '0:0'
            owners_path.write_text(json.dumps(owners))
        sys.exit(result)
    if args[0] in ('rm', 'rmdir'): sys.exit(real(args[0], [mapped(a) for a in args[1:]]))
    if args[:2] == ['systemctl', 'daemon-reload']:
        sys.exit(1 if os.environ.get('FAIL_RELOAD') == '1' else 0)
    sys.exit(98)
if name in ('cmp', 'stat'):
    if name == 'stat' and args[:2] == ['-c', '%u:%g']:
        dest = pathlib.Path(mapped(args[-1]))
        if not dest.exists(): sys.exit(1)
        owners_path = root / 'owners.json'
        owners = json.loads(owners_path.read_text()) if owners_path.exists() else {}
        actual = dest.stat()
        print(owners.get(args[-1], f'{actual.st_uid}:{actual.st_gid}'))
        sys.exit(0)
    sys.exit(real(name, [mapped(a) for a in args]))
if name == 'systemctl':
    with (root / 'calls').open('a') as f: f.write('systemctl ' + ' '.join(args) + '\n')
    sys.exit(1 if 'is-active' in args and os.environ.get('SESSION_RUNS') != '1' else 0)
if name == 'cargo':
    if os.environ.get('CHECK_BUILD_LOCK') == '1':
        import fcntl
        with (pathlib.Path.home() / '.local/lib/workspace/.install.lock').open('a') as lock:
            try: fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError: pass
            else: sys.exit('build began without the installation lock')
    crate = pathlib.Path.cwd().name
    with (root / 'calls').open('a') as f: f.write(crate + ' cargo ' + ' '.join(args) + '\n')
    if os.environ.get('FAIL_CRATE') == crate: sys.exit(1)
    target = pathlib.Path(os.environ.get('CARGO_TARGET_DIR', 'target')) / 'release'
    target.mkdir(parents=True, exist_ok=True)
    binaries = ([crate, crate + '-ctl'] if crate == 'workspace-resolver'
                else ['workspace-scratch'] if crate == 'workspace-scratch'
                else ['workspace-storage'] if crate == 'workspace-storage'
                else ['workspace-usage'] if crate == 'workspace-usage'
                else ['workspace-picker'] if crate == 'workspace-picker'
                else [crate, 'workspace-xsettings', 'workspace-agent', 'workspace-lock'])
    for binary in binaries:
        p = target / binary; p.write_text('#!/bin/sh\n# freshly built ' + binary + '\n'); p.chmod(0o755)
    sys.exit(0)
if name == 'update-desktop-database': sys.exit(0)
if name in ('cp', 'mv'):
    # Fails the one call whose arguments mention FAIL_<NAME>; the rest run for real.
    # TERM_MV instead lets the first such rename happen and stops the installer
    # right after it. FAIL_MV_AFTER_TERM fails the matching calls made after that stop.
    needle = os.environ.get('FAIL_' + name.upper())
    if needle and any(needle in a for a in args): sys.exit(1)
    needle = os.environ.get('FAIL_' + name.upper() + '_AFTER_TERM')
    if needle and any(needle in a for a in args) and (root / 'termed').exists(): sys.exit(1)
    needle = os.environ.get('TERM_' + name.upper())
    if needle and any(needle in a for a in args) and not (root / 'termed').exists():
        (root / 'termed').write_text('')
        import signal; os.kill(os.getppid(), signal.SIGTERM)
    sys.exit(real(name, args))
raise SystemExit('Unexpected fixture command: ' + name)
'''


class InstallUpdateTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='workspace-install-test-')
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.tree = self.root / 'checkout with spaces'
        shutil.copytree(REPO / 'desktop', self.tree / 'desktop', ignore=shutil.ignore_patterns('target', '__pycache__'))
        self.home = self.root / 'home'
        self.home.mkdir()
        self.bin = self.root / 'bin'
        self.bin.mkdir()
        for name in ['sudo', 'cmp', 'stat', 'systemctl', 'cargo', 'update-desktop-database']:
            p = self.bin / name
            p.write_text(COMMAND)
            p.chmod(0o755)
        self.env = dict(os.environ, HOME=str(self.home), FIXTURE_ROOT=str(self.root),
                        PATH=str(self.bin) + ':' + os.environ['PATH'])
        for key in ['CARGO_TARGET_DIR', 'WORKSPACE_INSTALL_LOCK_HELD', 'XDG_STATE_HOME', 'XDG_CONFIG_HOME']:
            self.env.pop(key, None)

    def run_script(self, name, *args, ok=True):
        result = subprocess.run(['bash', str(self.tree / 'desktop/session' / name), *args],
                                env=self.env, stdin=subprocess.DEVNULL, capture_output=True, text=True)
        if ok:
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0)
        return result

    def calls(self):
        return (self.root / 'calls').read_text() if (self.root / 'calls').exists() else ''

    def clear_calls(self):
        (self.root / 'calls').write_text('')

    def test_an_unknown_option_changes_nothing(self):
        for name, option in [('install-systemd-session.sh', '--nobuild'), ('install-session.sh', '--help')]:
            result = self.run_script(name, option, ok=False)
            self.assertEqual(result.returncode, 2, result.stderr)
        result = self.run_script('install-systemd-session.sh', '--help')
        self.assertIn('--no-build', result.stdout)
        self.assertEqual(self.calls(), '')
        self.assertEqual(list(self.home.iterdir()), [])

    def test_installer_builds_both_and_unchanged_install_needs_no_sudo(self):
        self.run_script('install-systemd-session.sh')
        self.assertIn('workspace-core cargo build --release --locked', self.calls())
        self.assertIn('workspace-scratch cargo build --release --locked', self.calls())
        self.assertTrue(os.access(self.home / '.local/lib/workspace/workspace-scratch', os.X_OK))
        self.assertFalse((self.home / '.config/systemd/user/workspace-scratch.timer').exists())
        self.assertIn('workspace-storage cargo build --release --locked', self.calls())
        self.assertTrue(os.access(self.home / '.local/lib/workspace/workspace-storage', os.X_OK))
        self.assertIn('workspace-picker cargo build --release --locked', self.calls())
        self.assertTrue(os.access(self.home / '.local/lib/workspace/workspace-picker', os.X_OK))
        locker = self.home / '.local/lib/workspace/workspace-lock'
        self.assertEqual(locker.stat().st_mode & 0o777, 0o755)
        self.assertIn('freshly built workspace-lock', locker.read_text())
        self.assertIn('workspace-resolver cargo build --release --locked', self.calls())
        self.assertIn('sudo systemctl daemon-reload', self.calls())
        self.clear_calls()
        self.run_script('install-systemd-session.sh', '--no-build')
        self.assertNotIn('sudo ', self.calls())
        self.assertNotIn('cargo ', self.calls())

    def test_storage_retirement_and_rollback_without_an_old_helper(self):
        self.run_script('install-systemd-session.sh')
        prefix = self.home / '.local/lib/workspace'
        storage = prefix / 'workspace-storage'
        binary = self.tree / 'desktop/workspace-storage/target/release/workspace-storage'
        binary.rename(binary.with_suffix('.absent'))
        result = self.run_script('install-systemd-session.sh', '--no-build')
        self.assertEqual(result.stdout.count('Retired workspace-storage'), 1)
        self.assertFalse(storage.exists())
        shim = self.bin / 'mv'
        shim.write_text(COMMAND)
        shim.chmod(0o755)
        self.env['FAIL_MV'] = '.workspace-shot.new.'
        result = self.run_script('install-systemd-session.sh', ok=False)
        self.assertIn('the previous installation is back in place', result.stderr)
        self.assertNotIn('has no workspace-storage', result.stderr)
        self.assertFalse(storage.exists())

    def test_voice_helper_is_optional_and_updates_with_core(self):
        manifest = self.tree / 'desktop/workspace-voice/Cargo.toml'
        manifest.parent.mkdir(exist_ok=True)
        manifest.touch()
        self.run_script('install-systemd-session.sh')
        installed = self.home / '.local/lib/workspace/workspace-voice'
        self.assertIn('workspace-voice cargo build --release --locked', self.calls())
        self.assertTrue(os.access(installed, os.X_OK))
        installed.write_text('old helper')
        self.clear_calls()
        self.run_script('workspace-update.sh', str(self.tree), '--no-restart')
        self.assertIn('workspace-voice cargo build --release --locked', self.calls())
        self.assertIn('freshly built workspace-voice', installed.read_text())
        manifest.unlink()
        self.run_script('install-systemd-session.sh', '--no-build')
        self.assertFalse(installed.exists())

    def test_voice_upgrade_and_retirement_roll_back_with_core(self):
        manifest = self.tree / 'desktop/workspace-voice/Cargo.toml'
        manifest.parent.mkdir(exist_ok=True)
        manifest.touch()
        self.run_script('install-systemd-session.sh')
        prefix = self.home / '.local/lib/workspace'
        (prefix / 'workspace-core').write_text('old core')
        (prefix / 'workspace-voice').write_text('old helper')
        self.env['FAIL_MV'] = '.workspace-shot.new.'
        shim = self.bin / 'mv'
        shim.write_text(COMMAND)
        shim.chmod(0o755)
        for missing in [False, True]:
            if missing:
                (manifest.parent / 'target/release/workspace-voice').unlink()
            self.run_script('install-systemd-session.sh', '--no-build', ok=False)
            self.assertEqual((prefix / 'workspace-core').read_text(), 'old core')
            self.assertEqual((prefix / 'workspace-voice').read_text(), 'old helper')
        del self.env['FAIL_MV']
        self.run_script('install-systemd-session.sh', '--no-build')
        self.assertFalse((prefix / 'workspace-voice').exists())

    def test_updater_rebuilds_and_installs_changed_resolver(self):
        self.run_script('install-systemd-session.sh')
        installed = self.root / 'system/usr/lib/workspace/workspace-resolver'
        installed.write_text('old resolver')
        self.clear_calls()
        self.run_script('workspace-update.sh', str(self.tree), '--no-restart')
        self.assertIn('workspace-resolver cargo build --release --locked', self.calls())
        self.assertIn('freshly built workspace-resolver', installed.read_text())
        self.assertNotIn('sudo systemctl daemon-reload', self.calls())
        self.assertNotIn('systemctl restart', self.calls())

    def test_updater_restarts_the_part_that_changed(self):
        self.run_script('install-systemd-session.sh')
        (self.tree / 'desktop/workspace-bar').mkdir(exist_ok=True)
        (self.tree / 'desktop/workspace-bar/bar.js').write_text('// changed')
        self.clear_calls()
        self.env['SESSION_RUNS'] = '1'
        result = self.run_script('workspace-update.sh', str(self.tree))
        self.assertIn('systemctl --user restart workspace-bar.service', self.calls())
        self.assertNotIn('restart workspace-notifications.service', self.calls())
        self.assertIn('restarted: bar', result.stdout)

    def test_deferred_root_step_includes_resolver_and_reload(self):
        self.env['DENY_SUDO'] = '1'
        self.run_script('install-systemd-session.sh')
        pending = self.home / '.local/share/workspace/pending-root-step.sh'
        self.assertEqual(pending.stat().st_mode & 0o777, 0o600)
        self.assertIn('/usr/lib/workspace/workspace-resolver', pending.read_text())
        self.assertIn('sudo systemctl daemon-reload', pending.read_text())
        self.assertEqual(self.calls().count('sudo '), 1)  # noninteractive credential probe only
        self.env.pop('DENY_SUDO')
        # The files wait in a private folder. By now the tree can be gone, or be someone else's.
        [files] = pending.parent.glob('pending-root-files*')
        self.assertEqual(files.stat().st_mode & 0o777, 0o700)
        self.assertNotIn(str(self.tree), pending.read_text())
        self.tree.rename(self.root / 'moved')
        result = subprocess.run(['bash', str(pending)], env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((self.root / 'system/usr/lib/workspace/workspace-resolver').exists())
        # Nothing is left once an installer could do it by itself.
        (self.root / 'moved').rename(self.tree)
        self.run_script('install-systemd-session.sh', '--no-build')
        self.assertFalse(pending.exists() or files.exists())

    def test_deferred_root_step_keeps_working_until_the_next_one_is_there(self):
        self.env['DENY_SUDO'] = '1'
        self.run_script('install-systemd-session.sh')
        data = self.home / '.local/share/workspace'
        pending = data / 'pending-root-step.sh'
        before, [files] = pending.read_text(), data.glob('pending-root-files*')
        # The second install stops when it would put its own script there.
        fake = self.bin / 'mv'
        fake.write_text(f'#!/bin/sh\ncase "$*" in *pending-root*) exit 1 ;; esac\nexec {shutil.which("mv")} "$@"\n')
        fake.chmod(0o755)
        self.run_script('install-systemd-session.sh', '--no-build', ok=False)
        self.assertEqual(pending.read_text(), before)
        self.assertEqual(list(data.glob('pending-root-files*')), [files])
        fake.unlink()
        self.run_script('install-systemd-session.sh', '--no-build')
        [now] = data.glob('pending-root-files*')
        self.assertNotEqual(now, files)
        self.env.pop('DENY_SUDO')
        result = subprocess.run(['bash', str(pending)], env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)

    MEMORY_CONF = '60-workspace-desktop.conf'

    def memory_files(self):
        """Where the installer puts the files for a full memory, and what they have to say."""
        system = self.root / 'system/etc/systemd/system'
        kept = ['[Slice]', 'MemoryMin=512M']
        return {
            system / 'user@.service.d' / self.MEMORY_CONF: ['[Service]', 'OOMScoreAdjust=-100', 'MemoryMin=512M', 'LimitMEMLOCK=8M:infinity'],
            system / 'user.slice.d' / self.MEMORY_CONF: kept,
            system / 'user-.slice.d' / self.MEMORY_CONF: kept,
            self.home / '.config/systemd/user/session.slice.d' / self.MEMORY_CONF: kept,
        }

    def assert_memory_files(self):
        for path, want in self.memory_files().items():
            self.assertTrue(path.is_file(), path)
            self.assertEqual(path.stat().st_mode & 0o777, 0o644, path)
            self.assertEqual([l for l in path.read_text().splitlines() if l and l[0] != '#'], want, path)

    def test_memory_protection_is_installed_and_repaired(self):
        result = self.run_script('install-systemd-session.sh')
        self.assert_memory_files()
        self.assertIn('when you restart the computer', result.stdout)
        # The user manager can't give the compositor a lower score than its own.
        compositor = self.home / '.config/systemd/user/workspace-compositor.service'
        self.assertIn('\nOOMScoreAdjust=-100\n', compositor.read_text())
        self.assertNotIn('restart user', self.calls())
        # Without a change there is no password and no note. A changed file comes back.
        self.clear_calls()
        result = self.run_script('install-systemd-session.sh', '--no-build')
        self.assertNotIn('sudo ', self.calls())
        self.assertNotIn('when you restart the computer', result.stdout)
        for path in self.memory_files(): path.write_text('[Slice]\n')
        self.run_script('install-systemd-session.sh', '--no-build')
        self.assert_memory_files()
        self.assertIn('sudo systemctl daemon-reload', self.calls())

    def test_deferred_root_step_keeps_the_memory_files_apart(self):
        # All of them have the same name, and wait in one folder.
        self.env['DENY_SUDO'] = '1'
        self.run_script('install-systemd-session.sh')
        self.env.pop('DENY_SUDO')
        pending = self.home / '.local/share/workspace/pending-root-step.sh'
        result = subprocess.run(['bash', str(pending)], env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_memory_files()
        self.assertIn('when you restart the computer', result.stdout)

    def test_deferred_root_step_leaves_a_file_off_that_was_switched_off_since(self):
        self.env['DENY_SUDO'] = '1'
        self.run_script('install-systemd-session.sh')
        self.env.pop('DENY_SUDO')
        [off, *others] = self.memory_files()
        off.parent.mkdir(parents=True)
        off.symlink_to('/dev/null')
        pending = self.home / '.local/share/workspace/pending-root-step.sh'
        result = subprocess.run(['bash', str(pending)], env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(off.is_symlink())
        for path in others: self.assertTrue(path.is_file(), path)

    def test_a_switched_off_memory_file_stays_off(self):
        # One of the system and the one of the user.
        [first, *between, last] = self.memory_files()
        for off in (first, last):
            off.parent.mkdir(parents=True)
            off.symlink_to('/dev/null')
        result = self.run_script('install-systemd-session.sh')
        for off in (first, last):
            self.assertTrue(off.is_symlink(), off)
        self.assertEqual(result.stdout.count('is switched off with a link to /dev/null'), 2)
        for path in between: self.assertTrue(path.is_file(), path)
        # Nothing is left to do, so the next run asks for no password.
        self.clear_calls()
        self.run_script('install-systemd-session.sh', '--no-build')
        self.assertNotIn('sudo ', self.calls())

    def test_documented_removal_takes_the_memory_files_away(self):
        guide = (REPO / 'desktop/RUNNING-AS-A-SESSION.md').read_text().split('## Removal', 1)[1]
        [commands] = [b.split('```')[0] for b in guide.split('```sh\n')[1:] if self.MEMORY_CONF in b.split('```')[0]]
        self.run_script('install-systemd-session.sh')
        # Someone else's file keeps its folder.
        files = list(self.memory_files())
        other = files[0].with_name('10-other.conf')
        other.write_text('[Service]\n')
        result = subprocess.run(['bash', '-e', '-c', commands], env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        for path in files: self.assertFalse(path.exists(), path)
        self.assertTrue(other.exists())
        for path in files[1:]: self.assertFalse(path.parent.exists(), path.parent)
        self.assertTrue((self.home / '.config/systemd/user/workspace-session.target').exists())

    def test_installs_the_extension_tool_by_name(self):
        self.run_script('install-systemd-session.sh')
        tool = self.home / '.local/bin/workspace-ext'
        self.assertFalse(tool.is_symlink())
        self.assertTrue(os.access(tool, os.X_OK))
        self.assertIn(str(self.home / '.local/lib/workspace/tools/workspace-ext/workspace-ext'), tool.read_text())

    def test_updater_refuses_a_recorded_tree_of_another_user(self):
        self.run_script('install-systemd-session.sh')
        record = self.home / '.local/share/workspace/source-tree'
        # A stat that names another owner stands in for a folder that changed hands.
        fake = self.bin / 'stat'
        real = fake.resolve() if fake.exists() else Path(shutil.which('stat'))
        if fake.is_symlink() or fake.exists(): fake.unlink()
        fake.write_text(f'#!/bin/sh\nfor a; do [ "$a" = "{record.read_text().strip()}" ] && {{ echo 54321; exit 0; }}; done\nexec {real} "$@"\n')
        fake.chmod(0o755)
        self.clear_calls()
        result = self.run_script('workspace-update.sh', '--no-build', '--no-restart', ok=False)
        self.assertIn('belongs to another user now', result.stderr)
        self.assertEqual(self.calls(), '')

    def test_updater_refuses_a_link_in_place_of_the_recorded_tree(self):
        self.run_script('install-systemd-session.sh')
        record = self.home / '.local/share/workspace/source-tree'
        # The checkout is gone, and somebody put a link there. /tmp belongs to root, and everyone can write in it.
        link = self.root / 'gone'
        record.write_text(f'{link}\n')
        for target, message in [('/tmp', 'belongs to another user now'), ('/nonexistent', 'is not there any more')]:
            link.symlink_to(target)
            self.clear_calls()
            result = self.run_script('workspace-update.sh', '--no-build', '--no-restart', ok=False)
            self.assertIn(message, result.stderr)
            self.assertEqual(self.calls(), '')
            link.unlink()
        # A link of our own to our own checkout stays fine.
        link.symlink_to(self.tree)
        result = self.run_script('workspace-update.sh', '--no-build', '--no-restart')
        self.assertIn('Checkout:', result.stdout)

    def test_deferred_root_step_replaces_an_untrusted_file(self):
        data = self.home / '.local/share/workspace'
        data.mkdir(parents=True)
        pending = data / 'pending-root-step.sh'
        elsewhere = self.root / 'elsewhere.sh'
        elsewhere.write_text('echo planted\n')
        self.env['DENY_SUDO'] = '1'
        # One left writable by everyone, then a symlink to a file of someone else's.
        for kind in ['world-writable', 'symlink']:
            with self.subTest(kind=kind):
                if pending.is_symlink() or pending.exists(): pending.unlink()
                if kind == 'symlink':
                    pending.symlink_to(elsewhere)
                else:
                    pending.write_text('echo planted\n')
                    pending.chmod(0o666)
                self.run_script('install-systemd-session.sh')
                self.assertFalse(pending.is_symlink())
                self.assertEqual(pending.stat().st_mode & 0o777, 0o600)
                self.assertNotIn('planted', pending.read_text())
                self.assertIn('/usr/local/bin/workspace-systemd-session', pending.read_text())
                self.assertEqual(elsewhere.read_text(), 'echo planted\n')
                self.assertEqual([p.name for p in data.glob('.pending-root-step.*')], [])

    def test_deferred_root_step_needs_a_private_directory(self):
        # Whoever can write to the directory can rename their own script over the
        # pending one before it runs with sudo.
        data = self.home / '.local/share/workspace'
        data.mkdir(parents=True)
        data.chmod(0o777)
        self.env['DENY_SUDO'] = '1'
        result = self.run_script('install-systemd-session.sh')
        self.assertEqual(data.stat().st_mode & 0o777, 0o755)
        self.assertIn('removed their write permission', result.stdout)
        self.assertEqual((data / 'pending-root-step.sh').stat().st_mode & 0o777, 0o600)
        # A directory of someone else's is refused. A symlink to one stands in for it,
        # since a test cannot chown. Every write the installer tries there fails.
        foreign = Path('/')
        if os.geteuid() == 0 or foreign.stat().st_uid == os.geteuid() or os.access(foreign, os.W_OK):
            self.skipTest('needs a directory owned by another user that this user cannot write')
        shutil.rmtree(data)
        data.symlink_to(foreign)
        result = self.run_script('install-systemd-session.sh', '--no-build', ok=False)
        self.assertIn('belongs to another user', result.stderr)
        self.assertFalse((foreign / 'pending-root-step.sh').exists())

    def test_leftovers_of_an_interrupted_install_are_removed(self):
        self.run_script('install-systemd-session.sh')
        prefix = self.home / '.local/lib/workspace'
        # Names a run killed outright (SIGKILL, power cut) leaves behind, under a PID
        # that is no longer running, and one under a live PID, which stays.
        gone = subprocess.Popen(['true'])
        gone.wait()
        stale = [prefix / f'.workspace-bar.new.{gone.pid}', prefix / f'.workspace-core.old.{gone.pid}',
                 prefix / f'.BUILD-INFO.src.{gone.pid}']
        stale[0].mkdir()
        (stale[0] / 'bar.js').write_text('half copied\n')
        stale[1].write_text('previous core\n')
        stale[2].write_text('version=old\n')
        live = prefix / f'.workspace-shot.new.{os.getpid()}'
        live.mkdir()
        result = self.run_script('install-systemd-session.sh', '--no-build')
        self.assertIn('An earlier install was interrupted; this install replaces the whole payload.',
                      result.stdout)
        for path in stale:
            self.assertFalse(path.exists(), path.name)
        self.assertTrue(live.is_dir())
        live.rmdir()
        result = self.run_script('install-systemd-session.sh', '--no-build')
        self.assertNotIn('interrupted', result.stdout)

    def test_failed_install_keeps_an_interrupted_install_backup(self):
        self.run_script('install-systemd-session.sh')
        prefix = self.home / '.local/lib/workspace'
        # A killed run's saved copy can be the only one left of what it replaced. A
        # run that fails while staging must not delete it.
        gone = subprocess.Popen(['true'])
        gone.wait()
        backup = prefix / f'.workspace-bar.old.{gone.pid}'
        backup.mkdir()
        (backup / 'bar.js').write_text('previous bar\n')
        for name in ['cp', 'mv']:
            (self.bin / name).write_text(COMMAND)
            (self.bin / name).chmod(0o755)
        self.env['FAIL_CP'] = '.workspace-shot.new.'
        result = self.run_script('install-systemd-session.sh', '--no-build', ok=False)
        del self.env['FAIL_CP']
        self.assertIn('An earlier install was interrupted', result.stdout)
        self.assertEqual((backup / 'bar.js').read_text(), 'previous bar\n')
        result = self.run_script('install-systemd-session.sh', '--no-build')
        self.assertIn('An earlier install was interrupted', result.stdout)
        self.assertFalse(backup.exists())
        self.assertEqual(sorted(p.name for p in prefix.glob('.*') if p.name != '.install.lock'), [])

    def use_failing_copies(self):
        for name in ['cp', 'mv']:
            (self.bin / name).write_text(COMMAND)
            (self.bin / name).chmod(0o755)

    def leftovers(self, prefix):
        return sorted(p.name for p in prefix.glob('.*') if p.name != '.install.lock')

    def test_component_missing_after_a_kill_between_renames_is_put_back(self):
        self.run_script('install-systemd-session.sh')
        prefix = self.home / '.local/lib/workspace'
        (prefix / 'workspace-bar/previous-marker').write_text('previous bar\n')
        (self.tree / 'desktop/workspace-bar/new-file').write_text('new\n')
        # A run killed between the two renames of workspace-bar: the previous tree is its
        # saved copy, the new tree is still staged, and $PREFIX/workspace-bar is gone.
        gone = subprocess.Popen(['true'])
        gone.wait()
        token = f'{gone.pid}-0123456789abcdef'
        (prefix / 'workspace-bar').rename(prefix / f'.workspace-bar.old.{token}')
        shutil.copytree(self.tree / 'desktop/workspace-bar', prefix / f'.workspace-bar.new.{token}')
        self.use_failing_copies()
        # This run fails while staging, before it publishes anything.
        self.env['FAIL_CP'] = '.workspace-shot.new.'
        result = self.run_script('install-systemd-session.sh', '--no-build', ok=False)
        self.assertIn('An earlier install was interrupted', result.stdout)
        self.assertIn('workspace-bar was missing; put back', result.stdout)
        self.assertEqual((prefix / 'workspace-bar/previous-marker').read_text(), 'previous bar\n')
        self.assertFalse((prefix / 'workspace-bar/new-file').exists())
        self.assertIn('previous installation is back in place', result.stderr)
        self.assertEqual(self.leftovers(prefix), [])
        # With only a staged copy left, that one goes back in.
        shutil.rmtree(prefix / 'workspace-bar')
        shutil.copytree(self.tree / 'desktop/workspace-bar', prefix / f'.workspace-bar.new.{gone.pid}')
        result = self.run_script('install-systemd-session.sh', '--no-build', ok=False)
        self.assertTrue((prefix / 'workspace-bar/new-file').exists())
        self.assertIn('workspace-bar is the copy an interrupted install had staged', result.stderr)
        self.assertNotIn('back in place', result.stderr)
        self.assertEqual(self.leftovers(prefix), [])
        # With nothing to put back, the failed run names what is missing.
        shutil.rmtree(prefix / 'workspace-bar')
        result = self.run_script('install-systemd-session.sh', '--no-build', ok=False)
        del self.env['FAIL_CP']
        self.assertIn(f'{prefix} has no workspace-bar. Run the installer again', result.stderr)
        self.assertNotIn('back in place', result.stderr)
        result = self.run_script('install-systemd-session.sh', '--no-build')
        self.assertTrue((prefix / 'workspace-bar/new-file').exists())
        self.assertFalse((prefix / 'workspace-bar/previous-marker').exists())
        self.assertEqual(self.leftovers(prefix), [])

    def test_leftover_with_the_installers_own_pid_is_not_taken_as_its_own(self):
        self.run_script('install-systemd-session.sh')
        prefix = self.home / '.local/lib/workspace'
        (prefix / 'workspace-bar/previous-marker').write_text('previous bar\n')
        # A dead run that had the PID this installer gets left its saved workspace-bar and
        # was killed before the new one went in. exec keeps the wrapper's PID, so the
        # name is planted under the installer's own PID.
        wrapper = self.root / 'same-pid.sh'
        wrapper.write_text('#!/bin/bash\nset -e\n'
                           f'prefix={shlex.quote(str(prefix))}\n'
                           'mv "$prefix/workspace-bar" "$prefix/.workspace-bar.old.$$"\n'
                           'exec bash "$@"\n')
        self.use_failing_copies()
        self.env['FAIL_CP'] = '.workspace-shot.new.'
        result = subprocess.run(['bash', str(wrapper), str(self.tree / 'desktop/session/install-systemd-session.sh'),
                                 '--no-build'], env=self.env, stdin=subprocess.DEVNULL,
                                capture_output=True, text=True)
        del self.env['FAIL_CP']
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('workspace-bar was missing; put back', result.stdout)
        self.assertEqual((prefix / 'workspace-bar/previous-marker').read_text(), 'previous bar\n')
        self.assertEqual(self.leftovers(prefix), [])

    def test_rollback_that_cannot_restore_a_tree_says_so(self):
        self.run_script('install-systemd-session.sh')
        prefix = self.home / '.local/lib/workspace'
        (prefix / 'workspace-core').write_text('previous core\n')
        (prefix / 'workspace-shot/previous-marker').write_text('old\n')
        # The new workspace-shot goes in, then the installer is stopped. Its rollback cannot
        # move that tree aside, and cannot delete it either: the copy of a read-only
        # directory keeps its contents.
        locked = self.tree / 'desktop/workspace-shot/locked'
        locked.mkdir()
        (locked / 'file').write_text('new\n')
        locked.chmod(0o555)
        self.addCleanup(locked.chmod, 0o755)
        for name in ['cp', 'mv']:
            (self.bin / name).write_text(COMMAND)
            (self.bin / name).chmod(0o755)
        self.env['TERM_MV'] = self.env['FAIL_MV_AFTER_TERM'] = '.workspace-shot.new.'
        result = self.run_script('install-systemd-session.sh', '--no-build', ok=False)
        del self.env['TERM_MV'], self.env['FAIL_MV_AFTER_TERM']
        (prefix / 'workspace-shot/locked').chmod(0o755)
        self.assertIn('could not roll back workspace-shot.', result.stderr)
        self.assertNotIn('back in place', result.stderr)
        # The previous tree was neither moved into the new one nor deleted.
        self.assertEqual([p.name for p in (prefix / 'workspace-shot').glob('.workspace-shot.*')], [])
        saved = list(prefix.glob('.workspace-shot.old.*'))
        self.assertEqual(len(saved), 1)
        self.assertTrue((saved[0] / 'previous-marker').exists())
        self.assertIn(f'previous copies are kept as {saved[0]}', result.stderr)
        self.assertEqual((prefix / 'workspace-core').read_text(), 'previous core\n')
        # The next run clears what this one left and publishes the whole payload.
        locked.chmod(0o755)
        result = self.run_script('install-systemd-session.sh', '--no-build')
        self.assertIn('An earlier install was interrupted', result.stdout)
        self.assertEqual(sorted(p.name for p in prefix.glob('.*') if p.name != '.install.lock'), [])
        self.assertFalse((prefix / 'workspace-shot/previous-marker').exists())
        self.assertTrue((prefix / 'workspace-shot/locked/file').exists())

    def test_resolver_build_failure_does_not_modify_payload(self):
        self.env['FAIL_CRATE'] = 'workspace-resolver'
        self.run_script('install-systemd-session.sh', ok=False)
        self.assertFalse((self.home / '.local/lib/workspace/workspace-core').exists())
        self.assertNotIn('sudo ', self.calls())

    def test_relative_and_absolute_cargo_target_directories(self):
        for target in ['custom-target', str(self.root / 'shared-target')]:
            with self.subTest(target=target):
                shutil.rmtree(self.root / 'system', ignore_errors=True)
                self.env['CARGO_TARGET_DIR'] = target
                self.run_script('workspace-update.sh', str(self.tree), '--no-restart')
                self.assertTrue((self.root / 'system/usr/lib/workspace/workspace-resolver-ctl').exists())

    def test_interactive_install_without_sudo_defers_root_step(self):
        self.run_script('install-systemd-session.sh')
        (self.root / 'system/usr/local/bin/workspace-systemd-session').unlink()
        (self.bin / 'sudo').unlink()
        # No host sudo can fall through PATH. Expose only the tools used by the
        # --no-build installer, preserving the fixture cmp/stat/systemctl wrappers.
        for name in ['bash', 'python3', 'dirname', 'mkdir', 'install', 'cp', 'mv',
                     'rm', 'sed', 'awk', 'ln', 'flock', 'grep', 'cat', 'mktemp', 'chmod']:
            tool = shutil.which(name)
            self.assertIsNotNone(tool, name)
            (self.bin / name).symlink_to(tool)
        self.env['PATH'] = str(self.bin)
        master, slave = pty.openpty()
        try:
            result = subprocess.run([str(self.bin / 'bash'),
                                     str(self.tree / 'desktop/session/install-systemd-session.sh'), '--no-build'],
                                    env=self.env, stdin=slave, capture_output=True, text=True)
        finally:
            os.close(master)
            os.close(slave)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        pending = self.home / '.local/share/workspace/pending-root-step.sh'
        self.assertIn('/usr/local/bin/workspace-systemd-session', pending.read_text())

    def test_supervisor_selects_the_release_binary_after_building(self):
        script = self.tree / 'desktop/dev-supervisor.sh'
        # Exercise the real preparation section, stopping before display setup or
        # process launch. $0 remains the real script path for its HERE resolution.
        parts = script.read_text().split('# Capture the HOST display', 1)
        self.assertEqual(len(parts), 2)
        program = parts[0] + '\nprintf "%s\\n" "$CORE_BIN"\n'
        for target, stale_debug in [('target', False), ('relative-target', True)]:
            with self.subTest(target=target):
                self.env['CARGO_TARGET_DIR'] = target
                self.env.pop('WORKSPACE_CORE_BIN', None)
                if stale_debug:
                    binary = self.tree / 'desktop/workspace-core' / target / 'debug/workspace-core'
                    binary.parent.mkdir(parents=True)
                    binary.write_text('#!/bin/sh\nexit 1\n')
                    binary.chmod(0o755)
                result = subprocess.run(['bash', '-c', program, str(script)], env=self.env,
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                expected = self.tree / 'desktop/workspace-core' / target / 'release/workspace-core'
                self.assertEqual(result.stdout.strip().splitlines()[-1], str(expected))
                self.assertTrue(expected.exists())

    def test_standalone_installer_refuses_to_run_without_flock(self):
        # Only expose the tools needed to reach the dependency check. This also
        # proves no Cargo build or payload installation begins without the lock.
        limited = self.root / 'without-flock'
        limited.mkdir()
        for name in ['bash', 'dirname', 'mkdir']:
            (limited / name).symlink_to(shutil.which(name))
        self.env['PATH'] = str(limited)
        result = self.run_script('install-systemd-session.sh', ok=False)
        self.assertIn('flock (util-linux) is required', result.stderr)
        self.assertNotIn('cargo ', self.calls())
        self.assertFalse((self.home / '.local/lib/workspace/workspace-bar').exists())

    def test_standalone_installer_holds_lock_during_builds(self):
        self.env['CHECK_BUILD_LOCK'] = '1'
        self.run_script('install-systemd-session.sh')
        self.assertIn('workspace-core cargo build', self.calls())
        self.assertIn('workspace-resolver cargo build', self.calls())

    def test_failed_system_reload_still_completes_user_install(self):
        self.env['FAIL_RELOAD'] = '1'
        result = self.run_script('install-systemd-session.sh')
        self.assertIn('systemd reload failed', result.stdout)
        self.assertIn('==> Done.', result.stdout)
        chooser = self.home / '.config/xdg-desktop-portal-wlr/Workspace'
        self.assertTrue(chooser.exists())
        # The deferred script must also explain a failed reload and finish.
        shutil.rmtree(self.root / 'system')
        self.env['DENY_SUDO'] = '1'
        self.run_script('install-systemd-session.sh', '--no-build')
        self.env.pop('DENY_SUDO')
        pending = self.home / '.local/share/workspace/pending-root-step.sh'
        result = subprocess.run(['bash', str(pending)], env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('systemd reload failed', result.stdout)

    def test_state_directory_is_private_and_x11_units_install(self):
        # An older install left the directory that holds session.log world-readable.
        state = self.home / '.local/state/workspace'
        state.mkdir(parents=True)
        state.chmod(0o755)
        self.run_script('install-systemd-session.sh')
        self.assertEqual(state.stat().st_mode & 0o777, 0o700)
        units = self.home / '.config/systemd/user'
        for unit in ['workspace-x11.socket', 'workspace-x11-hold.service', 'workspace-xwayland.service']:
            self.assertTrue((units / unit).is_file(), unit)
        for unit in units.glob('workspace-*'):
            text = unit.read_text() if unit.is_file() else ''
            if 'StateDirectory=workspace' in text:
                self.assertIn('StateDirectoryMode=0700', text, unit.name)
        # A wrapper from an older install publishes DISPLAY=:12 before any unit runs,
        # so the compositor (and every app) must start only after :12 is bound.
        compositor = (units / 'workspace-compositor.service').read_text()
        self.assertIn('After=workspace-x11.socket', compositor)
        self.assertIn('Wants=workspace-x11.socket', compositor)
        self.assertTrue((self.home / '.local/lib/workspace/cursor-env.sh').is_file())
        self.assertTrue((self.home / '.local/lib/workspace/keyboard-env.sh').is_file())
        self.assertTrue((self.home / '.local/bin/workspace-agent').is_file())
        self.assertTrue((self.home / '.local/lib/workspace/workspace-xsettings').is_file())
        self.assertIn('Wants=workspace-xsettings.service', (units / 'workspace-xwayland.service').read_text())
        self.assertIn('After=workspace-xwayland.service', (units / 'workspace-xsettings.service').read_text())
        # A surviving desktop portal won't activate xdpw just to read its source types.
        self.assertIn('Wants=xdg-desktop-portal-wlr.service', compositor)
        self.assertNotIn('Requires=xdg-desktop-portal-wlr.service', compositor)
        chooser = (self.home / '.config/xdg-desktop-portal-wlr/Workspace').read_text().splitlines()
        self.assertIn('chooser_type=simple', chooser)
        picker = self.home / '.local/lib/workspace/workspace-shot/run-output-chooser.sh'
        self.assertIn(f'chooser_cmd={picker}', chooser)
        self.assertTrue(os.access(picker, os.X_OK))
        helper = self.home / '.local/lib/workspace/x11-bridge.sh'
        self.assertEqual(helper.stat().st_mode & 0o777, 0o755)

    def test_trash_cleanup_installs_with_the_session(self):
        self.run_script('install-systemd-session.sh')
        units = self.home / '.config/systemd/user'
        service = units / 'workspace-trash-cleanup.service'
        timer = units / 'workspace-trash-cleanup.timer'
        self.assertIn('PartOf=workspace-session.target', service.read_text())
        self.assertIn('PartOf=workspace-session.target', timer.read_text())
        self.assertIn('workspace-trash-cleanup.timer', (units / 'workspace-session.target').read_text())
        self.assertTrue((self.home / '.local/lib/workspace/workspace-settings/clean-trash.js').exists())

    def test_failed_install_leaves_previous_payload_whole(self):
        self.run_script('install-systemd-session.sh')
        prefix = self.home / '.local/lib/workspace'
        (prefix / 'workspace-core').write_text('previous core\n')
        (prefix / 'workspace-bar/previous-marker').write_text('old\n')
        (prefix / 'workspace-wallpaper/previous-marker').write_text('old\n')
        (self.tree / 'desktop/workspace-bar/new-file').write_text('new\n')
        for name in ['cp', 'mv']:
            (self.bin / name).write_text(COMMAND)
            (self.bin / name).chmod(0o755)
        # A copy that fails while staging, a rename that fails halfway through
        # publishing, and a SIGTERM right after workspace-shot's new tree went in: by then
        # workspace-core, the helper scripts, workspace-bar and workspace-wallpaper are already swapped
        # in and must be put back. A failed rename of workspace-core's new file stops right
        # after its hard-linked backup was made, so backup and live file are one file.
        for key, needle in [('FAIL_CP', '.workspace-shot.new.'), ('FAIL_MV', '.workspace-shot.new.'),
                            ('TERM_MV', '.workspace-shot.new.'), ('FAIL_MV', '.workspace-core.new.')]:
            with self.subTest(failure=key):
                self.env[key] = needle
                result = self.run_script('install-systemd-session.sh', '--no-build', ok=False)
                self.env.pop(key)
                self.assertEqual((prefix / 'workspace-core').read_text(), 'previous core\n')
                self.assertTrue((prefix / 'workspace-bar/previous-marker').exists())
                self.assertTrue((prefix / 'workspace-wallpaper/previous-marker').exists())
                self.assertFalse((prefix / 'workspace-bar/new-file').exists())
                self.assertTrue((prefix / 'workspace-shot').is_dir())
                self.assertEqual(sorted(p.name for p in prefix.glob('.*') if p.name != '.install.lock'), [])
                self.assertIn('previous installation is back in place', result.stderr)
        self.run_script('install-systemd-session.sh', '--no-build')
        self.assertTrue((prefix / 'workspace-bar/new-file').exists())
        self.assertFalse((prefix / 'workspace-bar/previous-marker').exists())
        self.assertIn('freshly built workspace-core', (prefix / 'workspace-core').read_text())

    def test_failed_first_install_says_nothing_was_installed(self):
        prefix = self.home / '.local/lib/workspace'
        self.use_failing_copies()
        self.env['FAIL_CP'] = '.workspace-shot.new.'
        result = self.run_script('install-systemd-session.sh', ok=False)
        self.assertIn('nothing was installed', result.stderr)
        self.assertNotIn('has no', result.stderr)
        self.assertNotIn('back in place', result.stderr)
        self.assertFalse((prefix / 'workspace-core').exists())
        self.assertEqual(self.leftovers(prefix), [])

    def test_failed_upgrade_from_an_install_without_build_info(self):
        # Installs from before BUILD-INFO existed have none. A failed upgrade puts the
        # previous payload back, and that payload is whole without it.
        self.run_script('install-systemd-session.sh')
        prefix = self.home / '.local/lib/workspace'
        (prefix / 'BUILD-INFO').unlink()
        self.use_failing_copies()
        self.env['FAIL_CP'] = '.workspace-shot.new.'
        result = self.run_script('install-systemd-session.sh', '--no-build', ok=False)
        self.assertIn('previous installation is back in place', result.stderr)
        self.assertNotIn('has no', result.stderr)
        self.assertFalse((prefix / 'BUILD-INFO').exists())
        self.assertEqual(self.leftovers(prefix), [])

    def git(self, cwd, *args):
        subprocess.run(['git', '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                        '-c', 'commit.gpgsign=false', *args], cwd=cwd, check=True, capture_output=True)

    def build_info(self):
        text = (self.home / '.local/lib/workspace/BUILD-INFO').read_text()
        return dict(line.split('=', 1) for line in text.splitlines())

    def test_build_info_is_installed(self):
        # Neither a release archive nor a repository of its own. The enclosing
        # directory is a repository (a home kept in git), and its commit is not ours.
        # session/archive-commit still holds git's placeholder, so it names nothing.
        self.git(self.root, 'init', '-q')
        self.git(self.root, 'commit', '-q', '--allow-empty', '-m', 'home')
        self.run_script('install-systemd-session.sh')
        info = self.build_info()
        self.assertEqual(info['version'], 'unknown')
        self.assertEqual(info['commit'], 'unknown')
        core = self.home / '.local/lib/workspace/workspace-core'
        self.assertEqual(info['workspace-core-sha256'], hashlib.sha256(core.read_bytes()).hexdigest())
        # A checkout: the version and commit come from its own git.
        self.git(self.tree, 'init', '-q')
        self.git(self.tree, 'add', '-A')
        self.git(self.tree, 'commit', '-q', '-m', 'fixture')
        commit = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=self.tree, text=True).strip()
        self.run_script('install-systemd-session.sh', '--no-build')
        info = self.build_info()
        self.assertEqual(info['commit'], commit)
        self.assertTrue(commit.startswith(info['version'].removesuffix('-dirty')), info['version'])
        # A release archive: its own BUILD-INFO goes in unchanged.
        packaged = 'version=nightly-test\ncommit=0123456789abcdef\narch=x86_64\n'
        (self.tree / 'desktop/BUILD-INFO').write_text(packaged)
        self.run_script('install-systemd-session.sh', '--no-build')
        self.assertEqual((self.home / '.local/lib/workspace/BUILD-INFO').read_text(), packaged)
        prefix = self.home / '.local/lib/workspace'
        self.assertEqual(sorted(p.name for p in prefix.glob('.*') if p.name != '.install.lock'), [])

    def test_git_archive_names_its_commit(self):
        # An extracted `git archive` has neither a repository nor a BUILD-INFO. Git
        # wrote the commit into session/archive-commit, and the installer uses it.
        shutil.copy(REPO / '.gitattributes', self.tree / '.gitattributes')
        self.git(self.tree, 'init', '-q')
        self.git(self.tree, 'add', '-A')
        self.git(self.tree, 'commit', '-q', '-m', 'fixture')
        commit = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=self.tree, text=True).strip()
        extracted = self.root / 'extracted archive'
        extracted.mkdir()
        archive = subprocess.run(['git', 'archive', '--format=tar', 'HEAD'], cwd=self.tree,
                                 check=True, capture_output=True).stdout
        subprocess.run(['tar', '-x', '-C', str(extracted)], input=archive, check=True)
        self.assertIn(f'commit={commit}\n', (extracted / 'desktop/session/archive-commit').read_text())
        result = subprocess.run(['bash', str(extracted / 'desktop/session/install-systemd-session.sh')],
                                env=self.env, stdin=subprocess.DEVNULL, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        info = self.build_info()
        self.assertEqual(info['commit'], commit)
        self.assertEqual(info['version'], 'unknown')

    def test_wrong_ownership_is_repaired(self):
        self.run_script('install-systemd-session.sh')
        # Simulate ownership separately: fixtures must never chown host files.
        path = '/usr/lib/workspace/workspace-resolver-ctl'
        owners_file = self.root / 'owners.json'
        owners = json.loads(owners_file.read_text())
        owners[path] = '1234:1234'
        owners_file.write_text(json.dumps(owners))
        self.clear_calls()
        self.run_script('install-systemd-session.sh', '--no-build')
        self.assertEqual(json.loads(owners_file.read_text())[path], '0:0')
        self.assertIn('-o root -g root', self.calls())
        self.assertIn(path, self.calls())

    def test_wrong_mode_is_repaired(self):
        self.run_script('install-systemd-session.sh')
        installed = self.root / 'system/usr/lib/workspace/workspace-resolver-ctl'
        installed.chmod(0o644)
        self.clear_calls()
        self.run_script('install-systemd-session.sh', '--no-build')
        self.assertEqual(installed.stat().st_mode & 0o777, 0o755)
        self.assertIn('sudo install ', self.calls())


class PackagingTests(unittest.TestCase):
    def test_nightly_archive_without_arch_environment(self):
        with tempfile.TemporaryDirectory(prefix='workspace-package-test-') as directory:
            root = Path(directory)
            for name in ['README.md', 'LICENSE', 'LICENSES.md', 'CONTRIBUTING.md', 'SECURITY.md', 'AGENTS.md', 'docs/development.md', 'docs/archive/old.md', 'desktop/README.md', 'desktop/workspace-voice/Cargo.toml']:
                p = root / name
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text('fixture\n')
            (root / '.gitattributes').write_text('docs/archive export-ignore\n')
            for args in [['git', 'init', '-q'], ['git', 'add', '.'],
                         ['git', '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                          '-c', 'commit.gpgsign=false', 'commit', '-qm', 'fixture']]:
                subprocess.run(args, cwd=root, check=True, capture_output=True)
            for crate, binary in [('workspace-core', 'workspace-core'), ('workspace-core', 'workspace-xsettings'),
                                  ('workspace-core', 'workspace-lock'),
                                  ('workspace-core', 'workspace-agent'),
                                  ('workspace-scratch', 'workspace-scratch'),
                                  ('workspace-storage', 'workspace-storage'), ('workspace-storage', 'workspace-tmp'), ('workspace-usage', 'workspace-usage'),
                                  ('workspace-picker', 'workspace-picker'),
                                  ('workspace-voice', 'workspace-voice'),
                                  ('workspace-resolver', 'workspace-resolver'),
                                  ('workspace-resolver', 'workspace-resolver-ctl')]:
                p = root / 'desktop' / crate / 'target/release' / binary
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text('#!/bin/sh\nexit 0\n')
                p.chmod(0o755)
            (root / 'private-untracked.log').write_text('must not ship\n')
            for arch in [None, 'not-the-native-architecture']:
                with self.subTest(arch=arch):
                    env = dict(os.environ)
                    if arch is None: env.pop('ARCH', None)
                    else: env['ARCH'] = arch
                    result = subprocess.run(['bash', str(REPO / '.github/scripts/package-nightly.sh'),
                                             'test-fixture', 'dist'], cwd=root, env=env,
                                            capture_output=True, text=True)
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    archive = root / 'dist' / f'workspace-test-fixture-{os.uname().machine}.tar.zst'
                    self.assertTrue(archive.exists())
                    info = subprocess.check_output(['tar', '--zstd', '-xOf', str(archive),
                                                    'workspace-test-fixture/desktop/BUILD-INFO'], text=True)
                    self.assertIn('arch=' + os.uname().machine + '\n', info)
                    members = subprocess.check_output(['tar', '--zstd', '-tf', str(archive)], text=True).splitlines()
                    self.assertIn('workspace-test-fixture/docs/development.md', members)
                    self.assertIn('workspace-test-fixture/AGENTS.md', members)
                    self.assertIn('workspace-test-fixture/LICENSES.md', members)
                    self.assertIn('workspace-test-fixture/desktop/workspace-core/target/release/workspace-agent', members)
                    self.assertIn('workspace-test-fixture/desktop/workspace-scratch/target/release/workspace-scratch', members)
                    self.assertIn('workspace-test-fixture/desktop/workspace-storage/target/release/workspace-storage', members)
                    self.assertIn('workspace-test-fixture/desktop/workspace-usage/target/release/workspace-usage', members)
                    self.assertIn('workspace-test-fixture/desktop/workspace-picker/target/release/workspace-picker', members)
                    self.assertIn('workspace-test-fixture/desktop/workspace-core/target/release/workspace-xsettings', members)
                    self.assertIn('workspace-test-fixture/desktop/workspace-core/target/release/workspace-lock', members)
                    self.assertIn('workspace-test-fixture/desktop/workspace-voice/target/release/workspace-voice', members)
                    self.assertNotIn('workspace-test-fixture/docs/archive/old.md', members)
                    self.assertNotIn('workspace-test-fixture/private-untracked.log', members)
                    subprocess.run(['sha256sum', '-c', archive.name + '.sha256'],
                                   cwd=root / 'dist', check=True, capture_output=True)
                    shutil.rmtree(root / 'dist')


if __name__ == '__main__':
    unittest.main()
