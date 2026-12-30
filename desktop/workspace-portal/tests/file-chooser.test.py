"""Exercise the file chooser and "show in files" on a new bus. A stand-in plays the window.

Run with python desktop/workspace-portal/tests/file-chooser.test.py. Requires PyGObject and GJS.
"""
import json
import os
from pathlib import Path
import re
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
  <method name="ShowFolders"><arg type="as"/><arg type="s"/></method>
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
shown-crash) echo '{"shown":true}'; kill -9 $$ ;;
bad-call) exit 2 ;;
no-window) exit 3 ;;
wait) cat > /dev/null; echo ended > ended ;;
shown*) printf '%s\\n' '{"shown":true}' "${plan#shown}" ;;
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
const write = (line) => {
    const file = Gio.File.new_for_path(`${folder}/opens`).append_to(0, null);
    file.write_all(new TextEncoder().encode(`${JSON.stringify(line)}\n`), null);
    file.close(null);
};
let opened = 0;
exportFileChooser(bus, {
    trusted: (peer) => peer === '%(front)s',
    look: async () => ({ dark: true }),
    useGtk: () => has('screen-reader'),
    opens: ({ window, modal, asker, title = null }) => {
        const at = ++opened;
        write([at, window, modal, asker, title]);
        return () => write([at, 'over']);
    },
});
let minute = 0;
const tell = (...words) => print(JSON.stringify(words));
const app = (id, kinds) => ({ get_id: () => id, get_categories: () => kinds });
const [music, files, nemo] = [app('music.desktop', 'Audio;'), app('files.desktop', 'System;FileManager;'), app('nemo.desktop', null)];
const caja = app('caja-folder-handler.desktop', null);
const picks = [[music, [music, files], []], [music, [music], []], [music, [music, files], ['music.desktop']],
    [files, [nemo, files], []], [music, [music, nemo], []], [music, [music, caja], []], [null, [], []]];
exportFileManager(bus, {
    launch: (app, uris, token) => tell('launch', app.get_id(), uris, token),
    run: (argv, app, token) => tell('run', app.get_id(), argv, token),
    view: (uri, inside) => tell('view', uri, inside),
    now: () => (has('hurry') ? minute : (minute += 60000)),
    defaultApp: () => {
        if (!has('manager')) return null;
        const [id, command] = new TextDecoder().decode(GLib.file_get_contents(`${folder}/manager`)[1]).split('\\n');
        return { get_id: () => id, get_name: () => 'My files', get_commandline: () => command };
    },
});
tell(...picks.map((pick) => folderProgram(...pick)?.get_id() ?? null));
bus.own_name('%(bus)s', 0, () => print('"ready"'), null);
new GLib.MainLoop(null, false).run();
"""


class FileChooserTest(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.folder = Path(scratch.name)
        services = self.folder / 'services'
        services.mkdir()
        bus = Gio.TestDBus.new(Gio.TestDBusFlags.NONE)
        bus.add_service_dir(str(services))
        bus.up()
        self.addCleanup(bus.down)
        self.address = bus.get_bus_address()
        self.front = self.client()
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
                     WORKSPACE_PICKER_BIN=str(picker), WAYLAND_DISPLAY='none', DISPLAY='',
                     XDG_DATA_HOME=str(self.folder / 'data'), GSETTINGS_BACKEND='memory'))
        self.addCleanup(self.stop)
        self.assertEqual(self.told(), ['files.desktop', None, 'music.desktop', 'files.desktop', 'nemo.desktop', 'caja-folder-handler.desktop', None],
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
        # The portal names the connection of the app in the handle. Without a caller nobody has it.
        handle = f'{PATH}/request/{caller or "1_999999"}/t{self.calls}'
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

    def opens(self):
        """What the Core has heard since the last look. Each window has a number of its own."""
        file = self.folder / 'opens'
        lines = file.read_text().splitlines() if file.exists() else []
        file.unlink(missing_ok=True)
        return [json.loads(line) for line in lines]

    def test_core_hears_whose_window_opens(self):
        self.plan('{}')
        app = self.client()
        caller = app.get_unique_name()[1:].replace('.', '_')
        self.choose('OpenFile', caller=caller)
        self.assertTrue(self.ask()['modal'], 'unless the app says otherwise')
        self.choose('OpenFile', {'modal': GLib.Variant('b', False)}, caller=caller)
        self.assertFalse(self.ask()['modal'])
        first, second = self.pids()
        self.assertEqual(self.opens(), [[1, int(first), True, os.getpid(), None], [1, 'over'],
                                        [2, int(second), False, os.getpid(), None], [2, 'over']])
        # It has left, the handle has no name, or another program calls by itself.
        for more, asker in (({}, 0), ({'caller': 'x_y'}, 0), ({'client': app}, os.getpid())):
            self.choose('OpenFile', **more)
            self.assertEqual(self.opens()[0][1:], [int(self.pids()[-1]), True, asker, None], more)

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
        self.assertEqual((ask['what'], ask['folder'], ask['raw_name']), ('save', 'file:///a/', 'old%20name.txt'))
        self.assertNotIn('name', ask)
        # A name need not be text.
        self.choose('SaveFile', {'current_file': GLib.Variant('ay', b'/a/caf\xe9\0')})
        self.assertEqual(self.ask()['raw_name'], 'caf%E9')
        self.choose('SaveFiles', {'files': GLib.Variant('aay', [b'x.txt\0', b'\xe9\0'])})
        ask = self.ask()
        self.assertEqual((ask['what'], ask['files']), ('save-into', ['x.txt', '%E9']))
        # The app expects an address for each file, so a bad name refuses all of them.
        started = len(self.pids())
        for bad in (b'\0', b'..\0', b'a/b\0', b'x' * 256 + b'\0'):
            names = GLib.Variant('aay', [b'x.txt\0', bad, b'y\0'])
            self.assertEqual(self.choose('SaveFiles', {'files': names}), (2, {}), bad)
        self.assertEqual(len(self.pids()), started)
        self.choose('SaveFiles', {'files': GLib.Variant('aay', [b'\xe9' * 255 + b'\0'])})
        self.assertEqual(self.ask()['files'], ['%E9' * 255])

    def test_chosen_files_are_recent(self):
        file = self.folder / 'data/recently-used.xbel'

        def recent():
            return re.findall('<bookmark href="([^"]*)"', file.read_text()) if file.exists() else []
        self.plan('{}')
        self.choose('OpenFile')
        self.assertEqual(self.ask()['recent_since'], '')
        self.plan({'uris': ['file:///a/folder']})
        self.choose('OpenFile', {'directory': GLib.Variant('b', True)})
        # The app may still be writing this one.
        self.plan({'uris': ['file:///a/new%20film.mp4']})
        self.choose('SaveFile')
        self.until(lambda: recent() == ['file:///a/new%20film.mp4'], 'the saved file is not in the list')
        self.assertIn('name="org.example.App"', file.read_text())
        self.plan({'uris': ['file:///a/1.txt', 'file:///a/2.txt']})
        self.choose('OpenFile', app='')
        self.until(lambda: len(recent()) == 3, f'not three files: {recent()}')

    def test_cancel_and_crash(self):
        for plan in ('{}', 'shown{}', 'shown-crash'):
            self.plan(plan)
            self.assertEqual(self.choose('OpenFile'), (1, {}), plan)
        self.plan('shown{"uris": ["file:///a"]}')
        self.assertEqual(self.choose('OpenFile')[1]['uris'], ['file:///a'])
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
        # Long texts are cut before they get to the window, which shows less of them anyway.
        long = GLib.Variant('s', 'y' * (1 << 19))
        self.assertEqual(self.choose('SaveFile', {'current_name': long, 'accept_label': long,
                                                  'current_folder': GLib.Variant('ay', b'/' * 9000 + b'\0')},
                                     title='x' * (5 << 20))[0], 0)
        ask = self.ask()
        self.assertEqual([len(ask[name]) for name in ('title', 'name', 'accept')], [1000] * 3)
        self.assertNotIn('folder', ask)
        # Half of an emoji at the end would be a line that the picker can't read.
        half = 'x' * 999 + '😀'
        self.assertEqual(self.choose('SaveFile', {'current_name': GLib.Variant('s', half)}, title=half)[0], 0)
        ask = self.ask()
        self.assertEqual([ask['title'], ask['name']], ['x' * 999] * 2)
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
        for plan in ('{}', 'crash', 'shown-crash', 'nonsense', 'shown{"uris": ["file:///a"]}'):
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
        ours, no_window, gtk, over = self.opens()[-4:]
        self.assertEqual(no_window, [ours[0], 'over'], 'our own window never came')
        self.assertEqual(gtk[1:3] + gtk[4:], [os.getpid(), True, 'Title'], 'the window is of the portal of GTK')
        self.assertEqual(over, [gtk[0], 'over'])
        # A crash before there was a window, but not one after it, and not a bad call.
        self.plan('crash')
        self.assertEqual(self.choose('OpenFile', title='Crash'), (0, {'uris': ['file:///gtk']}))
        self.plan('shown-crash')
        self.assertEqual(self.choose('OpenFile'), (1, {}))
        self.plan('bad-call')
        self.assertEqual(self.choose('OpenFile'), (2, {}))
        started = len(self.pids())
        (self.folder / 'screen-reader').touch()
        self.assertEqual(self.choose('OpenFile', title='Read'), (0, {'uris': ['file:///gtk']}))
        self.assertEqual(got, ['Title', 'Crash', 'Read'])
        self.assertEqual(len(self.pids()), started, 'no window of ours')

    def test_a_call_that_ends_while_gtk_starts(self):
        # The bus starts the portal of GTK, which takes its time. The test takes the name for it.
        # The bus looks for new services by itself when it does not know a name.
        slow = self.folder / 'slow'
        slow.write_text(f'#!/bin/sh\ntouch "{self.folder}/starting"\nexec sleep 5\n')
        slow.chmod(0o755)
        (self.folder / 'services' / f'{GTK}.service').write_text(f'[D-BUS Service]\nName={GTK}\nExec={slow}\n')
        other = self.client()
        self.plan('no-window')
        handle, wait = self.start('OpenFile')
        self.until((self.folder / 'starting').exists, 'GTK was not asked')
        self.close(handle)
        other.call_sync('org.freedesktop.DBus', '/', 'org.freedesktop.DBus', 'RequestName',
                        GLib.Variant('(su)', (GTK, 0)), None, 0, 3000, None)
        self.assertEqual(wait(), (2, {}))
        # Only of our own window, which never came.
        self.assertEqual(self.opens(), [[1, int(self.pids()[0]), True, 0, None], [1, 'over']])

    def show(self, manager, uris, method='ShowItems', command='files %U'):
        if manager is None:
            (self.folder / 'manager').unlink(missing_ok=True)
        else:
            (self.folder / 'manager').write_text(f'{manager}\n{command}')
        self.front.call_sync(BUS, MANAGER_PATH, MANAGER, method,
                             GLib.Variant('(ass)', (uris, 'token')), None, 0, 3000, None)

    def tree(self):
        """Some files and folders. Returns the address of the folder that they are in."""
        top = self.folder / 'tree'
        for folder in ('a/d', 'e/f', 'h/not a file.desktop'):
            (top / folder).mkdir(parents=True)
        for file in ('a/b c.txt', 'run.desktop'):
            (top / file).touch()
        return top.as_uri()

    def test_show_items(self):
        top = self.tree()
        files = [f'{top}/a/b%20c.txt', f'{top}/a/d', f'{top}/e/f/']
        folders = [f'{top}/a/', f'{top}/e/']
        for manager in ('pcmanfm.desktop', 'caja-folder-handler.desktop'):
            self.show(manager, files)
            self.assertEqual(self.told(), ['launch', manager, folders, 'token'])
        for manager in ('filespace.desktop', 'org.kde.dolphin.desktop'):
            for command, argv in (('files %U', ['files']), ('"/home/a b/.local/bin/files" %U', ['/home/a b/.local/bin/files']),
                                  ('env A=1 files -caption %c %u', ['env', 'A=1', 'files', '-caption', 'My files'])):
                self.show(manager, files, command=command)
                self.assertEqual(self.told(), ['run', manager, [*argv, '--select', *files], 'token'])
            for command in ('/usr/bin/flatpak run --file-forwarding org.example.Files @@u %U @@', '"files %U', ''):
                self.show(manager, files, command=command)
                self.assertEqual(self.told(), ['launch', manager, folders, 'token'], command)
        self.show(None, files)
        self.assertEqual(self.told(), ['view', files[0], True])
        self.show('pcmanfm.desktop', ['-x', files[0].replace('file://', 'file://localhost')])
        self.assertEqual(self.told()[2], folders[:1], 'the bad ones are left out')
        self.show('pcmanfm.desktop', ['file:///'])
        self.assertEqual(self.told()[2], ['file:///'])
        # A name that is not UTF-8.
        self.show('pcmanfm.desktop', [f'{top}/a/caf%E9.txt'])
        self.assertEqual(self.told()[2], folders[:1])

    def test_only_files_of_this_computer(self):
        for wrong in ([], ['relative'], ['--help'], ['file:///' + 'x' * 9000], ['smb://server/share'],
                      ['https://example.org/'], ['file://server/a'], ['file:a'], ['file:///a%2Fb'], ['file:///a b']):
            for method in ('ShowItems', 'ShowFolders'):
                with self.assertRaisesRegex(GLib.Error, 'InvalidArgs', msg=wrong):
                    self.show('filespace.desktop', wrong, method)

    def test_show_folders(self):
        top = self.tree()
        # Some file managers run what they are given, so a file becomes its folder.
        for uri, shown in ((f'{top}/a', f'{top}/a'), (f'{top}/run.desktop', f'{top}/'),
                           (f'{top}/run.desktop/', f'{top}/'), (f'{top}/a/gone/deep', f'{top}/a/'),
                           (f'{top}/h/not%20a%20file.desktop', f'{top}/h/not%20a%20file.desktop')):
            self.show('filespace.desktop', [uri], 'ShowFolders')
            self.assertEqual(self.told(), ['launch', 'filespace.desktop', [shown], 'token'])
            self.show(None, [uri], 'ShowFolders')
            self.assertEqual(self.told(), ['view', shown, False])
        # What is said to be in a file must not open that file either.
        self.show('pcmanfm.desktop', [f'{top}/run.desktop/x'])
        self.assertEqual(self.told()[2], [f'{top}/'])
        self.show('org.kde.dolphin.desktop', [f'{top}/a', f'{top}/run.desktop', f'{top}/gone'], 'ShowFolders')
        self.assertEqual(self.told(), ['launch', 'org.kde.dolphin.desktop', [f'{top}/a', f'{top}/'], 'token'])

    def test_too_many_at_once(self):
        top = self.tree()
        (self.folder / 'hurry').touch()
        for _ in range(5):
            self.show('filespace.desktop', [f'{top}/a'], 'ShowFolders')
            self.told()
        for method in ('ShowItems', 'ShowFolders'):
            with self.assertRaisesRegex(GLib.Error, 'LimitsExceeded'):
                self.show('filespace.desktop', [f'{top}/a'], method)
        (self.folder / 'hurry').unlink()
        self.show('filespace.desktop', [f'{top}/e'], 'ShowFolders')
        self.assertEqual(self.told()[2], [f'{top}/e'], 'later it works again')

    def test_show_items_by_name(self):
        top = self.tree()
        file = f'{top}/a/b%20c.txt'
        # Without an answer on its own name, the folder has to do.
        self.show('org.gnome.Nautilus.desktop', [file])
        self.assertEqual(self.told(), ['launch', 'org.gnome.Nautilus.desktop', [f'{top}/a/'], 'token'])
        got = []

        def answer(connection, sender, path, interface, method, parameters, invocation):
            got.append((method, *parameters.unpack()))
            invocation.return_value(None)
        nautilus = self.client()
        nautilus.call_sync('org.freedesktop.DBus', '/', 'org.freedesktop.DBus', 'RequestName',
                           GLib.Variant('(su)', ('org.gnome.Nautilus', 0)), None, 0, 3000, None)
        # It never takes the call.
        self.show('org.gnome.Nautilus.desktop', [file])
        self.assertEqual(self.told(), ['launch', 'org.gnome.Nautilus.desktop', [f'{top}/a/'], 'token'])
        # It takes the call a moment after it has its name.
        self.show('org.gnome.Nautilus.desktop', [file])
        for _ in range(60):
            self.turn()
        nautilus.register_object(MANAGER_PATH, Gio.DBusNodeInfo.new_for_xml(MANAGER_XML).interfaces[0],
                                 answer, None, None)
        self.until(lambda: got, 'nobody asked again')
        self.assertEqual(got.pop(), ('ShowItems', [file], 'token'))
        for method in ('ShowItems', 'ShowItemProperties', 'ShowFolders'):
            self.show('org.gnome.Nautilus.desktop', [file], method)
            self.until(lambda: got, 'nobody asked Nautilus')
            shown = f'{top}/a/' if method == 'ShowFolders' else file
            self.assertEqual(got.pop(), (method, [shown], 'token'))


if __name__ == '__main__':
    unittest.main()
