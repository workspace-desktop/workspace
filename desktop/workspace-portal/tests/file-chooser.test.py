"""Exercise the file chooser and "show in files" on a new bus. A stand-in plays the window.

Run with python desktop/workspace-portal/tests/file-chooser.test.py. Requires PyGObject and GJS.
"""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest

from gi.repository import Gio, GLib

CONTEXT = GLib.MainContext.default()
BUS = 'org.example.Portal'
GTK = 'org.freedesktop.impl.portal.desktop.gtk'
PATH = '/org/freedesktop/portal/desktop'
CHOOSER = 'org.freedesktop.impl.portal.FileChooser'
REQUEST = 'org.freedesktop.impl.portal.Request'
MANAGER = 'org.freedesktop.FileManager1'
MANAGER_PATH = '/org/freedesktop/FileManager1'
MANAGER_XML = f"""<node><interface name="{MANAGER}">
  <method name="ShowItems"><arg type="as"/><arg type="s"/></method>
  <method name="ShowItemProperties"><arg type="as"/><arg type="s"/></method>
</interface></node>"""
CHOOSER_XML = f"""<node><interface name="{CHOOSER}"><method name="OpenFile">
  <arg type="o"/><arg type="s"/><arg type="s"/><arg type="s"/><arg type="a{{sv}}"/>
  <arg type="u" direction="out"/><arg type="a{{sv}}" direction="out"/></method></interface></node>"""
# Writes down its call and which files it inherited, then does what the test planned.
PICKER = """#!/bin/sh
cd "$PLAN" || exit 9
echo $$ >> pids
ls -l /proc/$$/fd > open-files
IFS= read -r line
printf '%s\\n' "$line" > ask.new
mv ask.new ask
plan=$(cat plan)
case "$plan" in
crash) kill -9 $$ ;;
no-window) exit 3 ;;
wait) cat > /dev/null; echo ended > ended ;;
*) printf '%s\\n' "$plan" ;;
esac
"""
MOCK = """
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { exportFileChooser } from '%(chooser)s';
import { exportFileManager, folderProgram } from '%(manager)s';
const bus = Gio.DBus.session;
const folder = GLib.getenv('PLAN');
const has = (name) => GLib.file_test(`${folder}/${name}`, GLib.FileTest.EXISTS);
exportFileChooser(bus, {
    trusted: (peer) => peer === '%(front)s',
    look: async () => ({ dark: true }),
    useGtk: () => has('screen-reader'),
    opens: (...said) => {
        const file = Gio.File.new_for_path(`${folder}/opens`).append_to(0, null);
        file.write_all(new TextEncoder().encode(`${JSON.stringify(said)}\n`), null);
        file.close(null);
    },
});
const tell = (...words) => print(JSON.stringify(words));
const app = (id, kinds) => ({ get_id: () => id, get_categories: () => kinds });
const [music, files, nemo] = [app('music.desktop', 'Audio;'), app('files.desktop', 'System;FileManager;'), app('nemo.desktop', null)];
const picks = [[music, [music, files], []], [music, [music], []], [music, [music, files], ['music.desktop']],
    [files, [nemo, files], []], [music, [music, nemo], []], [null, [], []]];
exportFileManager(bus, {
    launch: (app, uris, token) => tell('launch', app.get_id(), uris, token),
    run: (argv, app, token) => tell('run', app.get_id(), argv, token),
    view: (uri) => tell('view', uri),
    defaultApp: () => {
        if (!has('manager')) return null;
        const id = new TextDecoder().decode(GLib.file_get_contents(`${folder}/manager`)[1]);
        return { get_id: () => id, get_executable: () => (has('flatpak') ? '/usr/bin/flatpak' : id) };
    },
});
tell(...picks.map((pick) => folderProgram(...pick)?.get_id() ?? null));
bus.own_name('%(bus)s', 0, () => print('"ready"'), null);
new GLib.MainLoop(null, false).run();
"""


class FileChooserTest(unittest.TestCase):
    def setUp(self):
        bus = Gio.TestDBus.new(Gio.TestDBusFlags.NONE)
        bus.up()
        self.addCleanup(bus.down)
        self.address = bus.get_bus_address()
        self.front = self.client()
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.folder = Path(scratch.name)
        picker = self.folder / 'picker'
        picker.write_text(PICKER)
        picker.chmod(0o755)
        here = Path(__file__).resolve().parents[1]
        script = self.folder / 'mock.js'
        script.write_text(MOCK % {
            'chooser': (here / 'file-chooser.js').as_uri(), 'manager': (here / 'file-manager.js').as_uri(),
            'front': self.front.get_unique_name(), 'bus': BUS,
        })
        self.log = open(self.folder / 'log', 'w+')
        self.addCleanup(self.log.close)
        self.proc = subprocess.Popen(
            ['gjs', '-m', script], stdout=subprocess.PIPE, stderr=self.log, text=True,
            env=dict(os.environ, DBUS_SESSION_BUS_ADDRESS=self.address, PLAN=str(self.folder),
                     WORKSPACE_PICKER_BIN=str(picker), WAYLAND_DISPLAY='none', DISPLAY=''))
        self.addCleanup(self.stop)
        self.assertEqual(self.told(), ['files.desktop', None, 'music.desktop', 'files.desktop', 'nemo.desktop', None],
                         'the program for folders')
        self.assertEqual(self.told(), 'ready')
        self.calls = 0

    def stop(self):
        self.proc.terminate()
        self.proc.wait(timeout=4)
        self.proc.stdout.close()

    def told(self):
        return json.loads(self.proc.stdout.readline())

    def client(self):
        c = Gio.DBusConnection.new_for_address_sync(
            self.address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT |
            Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
        self.addCleanup(lambda: None if c.is_closed() else c.close_sync(None))
        return c

    def plan(self, plan):
        (self.folder / 'plan').write_text(plan if isinstance(plan, str) else json.dumps(plan))

    def ask(self):
        """What the window got, once it has it."""
        self.until((self.folder / 'ask').exists, 'no window')
        ask = json.loads((self.folder / 'ask').read_text())
        (self.folder / 'ask').unlink()
        return ask

    def pids(self):
        """The windows that have started."""
        file = self.folder / 'pids'
        return file.read_text().split() if file.exists() else []

    def until(self, done, why):
        end = time.monotonic() + 10
        while not done():
            self.assertLess(time.monotonic(), end, why)
            self.turn()

    @staticmethod
    def turn():
        CONTEXT.iteration(False)
        time.sleep(0.005)

    def start(self, method, options=None, client=None, title='Title', app='org.example.App', caller=None):
        """Call the portal. Returns the handle and a function that waits for the answer."""
        self.calls += 1
        # The portal names the connection of the app in the handle.
        handle = f'{PATH}/request/{caller or "1_1"}/t{self.calls}'
        answers = []

        def done(connection, result):
            try:
                answers.append(connection.call_finish(result).unpack())
            except GLib.Error as e:
                answers.append(e)
        (client or self.front).call(
            BUS, PATH, CHOOSER, method,
            GLib.Variant('(osssa{sv})', (handle, app, 'wayland:abc', title, options or {})),
            None, 0, 12000, None, done)

        def wait():
            self.until(lambda: answers, 'no answer')
            if isinstance(answers[0], GLib.Error):
                raise answers[0]
            return answers[0]
        return handle, wait

    def choose(self, method, options=None, **more):
        return self.start(method, options, **more)[1]()

    def close(self, handle, client=None):
        (client or self.front).call_sync(BUS, handle, REQUEST, 'Close', None, None, 0, 3000, None)

    def test_open(self):
        pictures = ('Pictures', [(0, '*.png'), (1, 'image/jpeg')])
        everything = ('All', [(0, '*')])
        self.plan({'uris': ['file:///a%20b.png'], 'filter': 1, 'choices': [1, 1]})
        code, results = self.choose('OpenFile', {
            'accept_label': GLib.Variant('s', '_Import'),
            'filters': GLib.Variant('a(sa(us))', [pictures, everything]),
            'current_filter': GLib.Variant('(sa(us))', everything),
            'choices': GLib.Variant('a(ssa(ss)s)', [
                ('enc', 'Encoding', [('u8', 'UTF-8'), ('l1', 'Latin 1')], 'l1'),
                ('ro', 'Read only', [], 'false')]),
            'current_folder': GLib.Variant('ay', b'/home/x/\xff #\0'),
        })
        self.assertEqual((code, results), (0, {
            'uris': ['file:///a%20b.png'], 'writable': True, 'current_filter': everything,
            'choices': [('enc', 'l1'), ('ro', 'true')]}))
        ask = self.ask()
        self.assertEqual(ask['what'], 'open')
        self.assertEqual(ask['app'], 'org.example.App')
        self.assertEqual(ask['parent'], 'wayland:abc')
        self.assertEqual(ask['accept'], '_Import')
        self.assertEqual(ask['filter'], 1)
        self.assertEqual(ask['filters'][0], {'label': 'Pictures', 'rules': [[0, '*.png'], [1, 'image/jpeg']]})
        self.assertEqual([c['chosen'] for c in ask['choices']], [1, 0])
        self.assertEqual(ask['folder'], 'file:///home/x/%FF%20%23')
        self.assertEqual(ask['look'], {'dark': True})
        self.assertFalse(ask['several'] or ask['folders'])

    def test_core_hears_whose_window_opens(self):
        def opens():
            file = self.folder / 'opens'
            lines = file.read_text().splitlines() if file.exists() else []
            file.unlink(missing_ok=True)
            return [json.loads(line) for line in lines]
        self.plan('{}')
        app = self.client()
        caller = app.get_unique_name()[1:].replace('.', '_')
        self.choose('OpenFile', caller=caller)
        self.assertTrue(self.ask()['modal'], 'unless the app says otherwise')
        self.choose('OpenFile', {'modal': GLib.Variant('b', False)}, caller=caller)
        self.assertFalse(self.ask()['modal'])
        first, second = self.pids()
        self.assertEqual(opens(), [[int(first), True, os.getpid()], [int(second), False, os.getpid()]])
        # It has left, the handle has no name, or another program calls by itself.
        for more, asker in (({'caller': '1_999999'}, 0), ({'caller': 'x_y'}, 0), ({'client': app}, os.getpid())):
            self.choose('OpenFile', **more)
            self.assertEqual(opens(), [[int(self.pids()[-1]), True, asker]], more)

    def test_several_and_folder(self):
        self.plan({'uris': ['file:///a', 'file:///b']})
        self.assertEqual(self.choose('OpenFile', {'multiple': GLib.Variant('b', True)})[1]['uris'],
                         ['file:///a', 'file:///b'])
        self.assertTrue(self.ask()['several'])
        self.plan({'uris': ['file:///a']})
        self.assertEqual(self.choose('OpenFile', {'directory': GLib.Variant('b', True)})[0], 0)
        self.assertTrue(self.ask()['folders'])

    def test_save(self):
        self.plan({'uris': ['file:///a/b.txt']})
        self.assertEqual(self.choose('SaveFile', {'current_name': GLib.Variant('s', 'b.txt')}),
                         (0, {'uris': ['file:///a/b.txt']}))
        self.assertEqual(self.ask()['name'], 'b.txt')
        self.choose('SaveFile', {'current_file': GLib.Variant('ay', b'/a/old name.txt\0')})
        ask = self.ask()
        self.assertEqual((ask['what'], ask['folder'], ask['name']), ('save', 'file:///a/', 'old name.txt'))
        self.choose('SaveFiles', {'files': GLib.Variant('aay', [b'x.txt\0', b'\xe9\0'])})
        ask = self.ask()
        self.assertEqual((ask['what'], ask['files']), ('save-into', ['x.txt', '%E9']))

    def test_cancel_and_crash(self):
        for plan in ('{}', 'crash'):
            self.plan(plan)
            self.assertEqual(self.choose('OpenFile'), (1, {}), plan)
        # An answer that is no file of this computer, or no answer at all, is not passed on.
        for plan in ('{"uris": ["https://example.org/"]}', 'nonsense'):
            self.plan(plan)
            self.assertEqual(self.choose('OpenFile'), (2, {}), plan)

    def test_app_closes_or_leaves(self):
        self.plan('wait')
        handle, wait = self.start('OpenFile')
        self.ask()
        stranger = self.client()
        with self.assertRaisesRegex(GLib.Error, 'AccessDenied'):
            self.close(handle, stranger)
        self.close(handle)
        self.assertEqual(wait()[0], 2)
        self.start('OpenFile', client=stranger)
        self.assertEqual(self.ask()['app'], '', 'only the portal knows the app')
        window = Path('/proc') / self.pids()[-1]
        stranger.close_sync(None)
        self.until(lambda: not window.exists(), 'the window stayed')

    def test_portal_ends(self):
        # The window sees the end of its input.
        self.plan('wait')
        self.start('OpenFile')
        self.ask()
        self.proc.kill()
        self.until((self.folder / 'ended').exists, 'the window stayed')

    def test_too_many(self):
        self.plan('wait')
        started = [self.start('OpenFile') for _ in range(3)]
        self.assertEqual(self.choose('OpenFile'), (2, {}))
        # Another app still gets its window.
        started.append(self.start('OpenFile', app='org.example.Other'))
        self.until(lambda: len(self.pids()) == 4, 'too few windows')
        for handle, wait in started:
            self.close(handle)
            self.assertEqual(wait()[0], 2)

    def test_wrong_options(self):
        self.plan({'uris': ['file:///a']})
        code, _ = self.choose('OpenFile', {
            'multiple': GLib.Variant('s', 'yes'), 'filters': GLib.Variant('u', 3),
            'choices': GLib.Variant('as', ['x']), 'current_folder': GLib.Variant('ay', b'relative\0'),
            'current_filter': GLib.Variant('s', 'x'), 'accept_label': GLib.Variant('s', 'x' * (2 << 20)),
        })
        self.assertEqual(code, 0)
        ask = self.ask()
        self.assertEqual((ask['several'], ask['filters'], ask['choices'], ask['accept']), (False, [], [], ''))
        self.assertNotIn('folder', ask)
        self.assertEqual(self.choose('OpenFile', title='x' * (5 << 20)), (2, {}))
        self.assertEqual(self.choose('OpenFile')[0], 0)

    def test_long_lists(self):
        self.plan({'uris': ['file:///a'], 'filter': 0})
        current = ('Mine', [(0, '*.' + 'x' * 900_000)])
        start = time.monotonic()
        code, results = self.choose('OpenFile', {
            'filters': GLib.Variant('a(sa(us))', [('', [])] * 30_000),
            'current_filter': GLib.Variant('(sa(us))', current),
            'choices': GLib.Variant('a(ssa(ss)s)', [(str(n), '', [], '') for n in range(5000)]),
        })
        self.assertLess(time.monotonic() - start, 5, 'the other portals wait for this')
        self.assertEqual((code, results['current_filter']), (0, current))
        ask = self.ask()
        self.assertEqual((len(ask['filters']), len(ask['choices']), ask['filter']), (101, 16, 0))
        names = GLib.Variant('aay', [b'x\0'] * 1001)
        self.assertEqual(self.choose('SaveFiles', {'files': names}), (2, {}))

    def test_nothing_stays_open(self):
        def pipes():
            files = Path(f'/proc/{self.proc.pid}/fd')
            return sum(os.readlink(file).startswith('pipe:') for file in files.iterdir())
        before = pipes()
        for plan in ('{}', 'crash', 'nonsense', '{"uris": ["file:///a"]}'):
            self.plan(plan)
            self.choose('OpenFile')
        self.until(lambda: pipes() == before, 'a pipe stayed open')

    def test_nothing_else_is_inherited(self):
        self.plan('{}')
        self.choose('OpenFile')
        lines = (self.folder / 'open-files').read_text().splitlines()
        files = {line.split(' -> ')[1] for line in lines if ' -> ' in line}
        # The numbers say little: a shell keeps copies and its script open under numbers of its own.
        others = {file for file in files if not file.startswith(str(self.folder))}
        self.assertTrue(all(file.startswith('pipe:') for file in others), others)
        self.assertEqual(len(others), 2, 'the call and the answer')

    def test_gtk_is_the_way_back(self):
        got = []

        def answer(connection, sender, path, interface, method, parameters, invocation):
            got.append(parameters.unpack()[3])
            invocation.return_value(GLib.Variant('(ua{sv})', (0, {'uris': GLib.Variant('as', ['file:///gtk'])})))
        other = self.client()
        info = Gio.DBusNodeInfo.new_for_xml(CHOOSER_XML).interfaces[0]
        self.plan('no-window')
        self.assertEqual(self.choose('OpenFile'), (2, {}), 'without either')
        other.register_object(PATH, info, answer, None, None)
        other.call_sync('org.freedesktop.DBus', '/', 'org.freedesktop.DBus', 'RequestName',
                        GLib.Variant('(su)', (GTK, 0)), None, 0, 3000, None)
        self.assertEqual(self.choose('OpenFile'), (0, {'uris': ['file:///gtk']}))
        told = (self.folder / 'opens').read_text().splitlines()[-1]
        self.assertEqual(json.loads(told)[:2], [os.getpid(), True], 'the window is of the portal of GTK')
        started = len(self.pids())
        (self.folder / 'screen-reader').touch()
        self.assertEqual(self.choose('OpenFile', title='Read'), (0, {'uris': ['file:///gtk']}))
        self.assertEqual(got, ['Title', 'Read'])
        self.assertEqual(len(self.pids()), started, 'no window of ours')

    def show(self, manager, uris, method='ShowItems'):
        if manager is None:
            (self.folder / 'manager').unlink(missing_ok=True)
        else:
            (self.folder / 'manager').write_text(manager)
        self.front.call_sync(BUS, MANAGER_PATH, MANAGER, method,
                             GLib.Variant('(ass)', (uris, 'token')), None, 0, 3000, None)

    def test_show_items(self):
        files = ['file:///a/b%20c.txt', 'file:///a/d', 'file:///e/f/']
        folders = ['file:///a/', 'file:///e/']
        for manager in ('filespace.desktop', 'cockpit.desktop', 'pcmanfm.desktop'):
            self.show(manager, files)
            self.assertEqual(self.told(), ['launch', manager, folders, 'token'])
        self.show('org.kde.dolphin.desktop', files)
        self.assertEqual(self.told(), ['run', 'org.kde.dolphin.desktop',
                                       ['org.kde.dolphin.desktop', '--select', *files], 'token'])
        (self.folder / 'flatpak').touch()
        self.show('org.kde.dolphin.desktop', files)
        self.assertEqual(self.told(), ['launch', 'org.kde.dolphin.desktop', folders, 'token'])
        self.show('org.kde.dolphin.desktop', files[:1], 'ShowFolders')
        self.assertEqual(self.told(), ['launch', 'org.kde.dolphin.desktop', files[:1], 'token'])
        self.show(None, files)
        self.assertEqual(self.told(), ['view', files[0]])
        for wrong in ([], ['relative'], ['--help'], ['file:///' + 'x' * 9000]):
            with self.assertRaisesRegex(GLib.Error, 'InvalidArgs'):
                self.show('filespace.desktop', wrong)
        self.show('filespace.desktop', ['-x', 'file:///a/b'])
        self.assertEqual(self.told()[2], ['file:///a/'], 'the bad ones are left out')

    def test_show_items_by_name(self):
        # Without an answer on its own name, the folder has to do.
        self.show('org.gnome.Nautilus.desktop', ['file:///a/b'])
        self.assertEqual(self.told(), ['launch', 'org.gnome.Nautilus.desktop', ['file:///a/'], 'token'])
        got = []

        def answer(connection, sender, path, interface, method, parameters, invocation):
            got.append((method, *parameters.unpack()))
            invocation.return_value(None)
        nautilus = self.client()
        nautilus.register_object(MANAGER_PATH, Gio.DBusNodeInfo.new_for_xml(MANAGER_XML).interfaces[0],
                                 answer, None, None)
        nautilus.call_sync('org.freedesktop.DBus', '/', 'org.freedesktop.DBus', 'RequestName',
                           GLib.Variant('(su)', ('org.gnome.Nautilus', 0)), None, 0, 3000, None)
        for method in ('ShowItems', 'ShowItemProperties'):
            self.show('org.gnome.Nautilus.desktop', ['file:///a/b'], method)
        self.until(lambda: len(got) == 2, 'nobody asked Nautilus')
        self.assertEqual(got, [(m, ['file:///a/b'], 'token') for m in ('ShowItems', 'ShowItemProperties')])


if __name__ == '__main__':
    unittest.main()
