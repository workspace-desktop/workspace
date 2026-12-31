"""Run with python desktop/workspace-portal/tests/polkit.test.py. Requires PyGObject and GJS."""
import base64
import os
from pathlib import Path
import pwd
import select
import socket
import subprocess
import tempfile
import time
import unittest

from gi.repository import Gio, GLib

AUTHORITY = 'org.freedesktop.PolicyKit1'
AGENT = AUTHORITY + '.AuthenticationAgent'
PORTAL = 'org.freedesktop.impl.portal.desktop.workspace'
SCHEMA = Gio.SettingsSchemaSource.get_default() and Gio.SettingsSchemaSource.get_default().lookup(
    'org.gnome.desktop.interface', True)
GNOME_KEYS = SCHEMA.list_keys() if SCHEMA else []
XML = """
<node><interface name="org.freedesktop.PolicyKit1.Authority">
  <method name="RegisterAuthenticationAgent">
    <arg type="(sa{sv})" direction="in"/>
    <arg type="s" direction="in"/>
    <arg type="s" direction="in"/>
  </method>
</interface></node>
"""


class AgentTest(unittest.TestCase):
    def start_portal(self, session_id=None, register_delay_ms=0, env=None):
        bus = Gio.TestDBus.new(Gio.TestDBusFlags.NONE)
        bus.up()
        self.addCleanup(bus.down)
        address = bus.get_bus_address()
        self.conn = Gio.DBusConnection.new_for_address_sync(
            address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT |
            Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
        self.addCleanup(self.conn.close_sync, None)
        self.conn.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus',
                            'org.freedesktop.DBus', 'RequestName',
                            GLib.Variant('(su)', (AUTHORITY, 0)), None, 0, 3000, None)
        loop = GLib.MainLoop()
        self.portal_ready_at = None
        self.agent_registered_at = None

        def portal_appeared(_conn, _name, _owner):
            if self.portal_ready_at is None:
                self.portal_ready_at = time.monotonic()
                if self.agent_registered_at is not None:
                    loop.quit()

        watch = Gio.bus_watch_name_on_connection(
            self.conn, PORTAL, Gio.BusNameWatcherFlags.NONE, portal_appeared, None)
        self.addCleanup(Gio.bus_unwatch_name, watch)

        def register(conn, sender, path, interface, method, params, invocation):
            self.sender = sender
            self.subject, _, self.path = params.unpack()

            def finish():
                invocation.return_value(None)
                self.agent_registered_at = time.monotonic()
                if self.portal_ready_at is not None:
                    loop.quit()
                return GLib.SOURCE_REMOVE

            if register_delay_ms > 0:
                GLib.timeout_add(register_delay_ms, finish)
            else:
                finish()

        info = Gio.DBusNodeInfo.new_for_xml(XML)
        obj = self.conn.register_object('/org/freedesktop/PolicyKit1/Authority',
                                        info.interfaces[0], register, None, None)
        self.addCleanup(self.conn.unregister_object, obj)
        home = tempfile.TemporaryDirectory()
        self.addCleanup(home.cleanup)
        self.control, child = socket.socketpair()
        self.addCleanup(self.control.close)
        self.control.settimeout(4)
        self.reader = self.control.makefile('rb')
        self.addCleanup(self.reader.close)
        with child:
            env = dict(os.environ, DBUS_SYSTEM_BUS_ADDRESS=address, DBUS_SESSION_BUS_ADDRESS=address,
                       WORKSPACE_CONTROL_FD=str(child.fileno()), XDG_CURRENT_DESKTOP='Workspace',
                       XDG_CONFIG_HOME=home.name, XDG_STATE_HOME=home.name,
                       XDG_DATA_HOME=home.name, GSETTINGS_BACKEND='memory', GIO_USE_VFS='local') | (env or {})
            if session_id:
                env['XDG_SESSION_ID'] = session_id
            else:
                env.pop('XDG_SESSION_ID', None)
            self.portal_env = env
            self.portal = subprocess.Popen(
                ['gjs', '-m', Path(__file__).with_name('run-mock-portal.js')], env=env,
                pass_fds=(child.fileno(),), stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.addCleanup(self.stop_portal)
        timeout = GLib.timeout_add_seconds(4, loop.quit)
        loop.run()
        if self.agent_registered_at is None or self.portal_ready_at is None:
            self.fail('Agent or portal did not register')
        GLib.source_remove(timeout)
        self.assertEqual(self.subject[0], 'unix-session')
        self.assertEqual(self.path, '/org/workspacedesktop/PolkitAgent')

    def stop_portal(self):
        if self.portal.stdout.closed:
            return
        self.portal.terminate()
        log, _ = self.portal.communicate(timeout=4)
        self.assertNotIn(b'Leaked ', log)
        for value in ['test-only-秘密'.encode(), b'wrong-test-only', b'error-test-only']:
            self.assertNotIn(value, log)
            self.assertNotIn(base64.b64encode(value), log)

    def start_request(self, program='/usr/bin/example'):
        self.start_portal()
        self.request(program)

    def request(self, program='/usr/bin/example'):
        details = {'command_line': 'private arguments', 'polkit.caller-pid': '4321'}
        if program:
            details['program'] = program
        params = GLib.Variant('(sssa{ss}sa(sa{sv}))', (
            'org.example.edit', 'Edit settings', '',
            details,
            'test-cookie', [('unix-user', {'uid': GLib.Variant('u', os.getuid())})]))
        self.loop = GLib.MainLoop()

        def complete(conn, result):
            self.result = result
            self.loop.quit()

        self.conn.call(self.sender, self.path, AGENT, 'BeginAuthentication', params,
                       None, 0, 5000, None, complete)
        kind, title, body, asker = self.reader.readline().split()
        self.assertEqual(kind, b'AUTH')
        self.assertEqual(asker, b'4321')
        self.assertEqual(base64.b64decode(title), b'Edit settings')
        name = pwd.getpwuid(os.getuid()).pw_name
        self.assertEqual(base64.b64decode(body).decode(),
                         f'Action: org.example.edit\nProgram: {program or "Not provided"}\n'
                         f'Authenticate as: {name}\n\nPassword:')

    def finish_request(self):
        self.loop.run()
        return self.conn.call_finish(self.result).unpack()

    def test_display_session(self):
        self.start_portal()
        self.assertEqual(self.subject[1], {'session-id': 'display-42'})

    def test_stale_session_id(self):
        self.start_portal('old-login')
        self.assertEqual(self.subject[1], {'session-id': 'display-42'})

    def test_slow_authority_does_not_block_portal(self):
        self.start_portal(register_delay_ms=400)
        self.assertIsNotNone(self.portal_ready_at)
        self.assertIsNotNone(self.agent_registered_at)
        self.assertGreater(self.agent_registered_at - self.portal_ready_at, 0.25)

    def test_polkit_restarts(self):
        def name(method, *args):
            self.conn.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', method,
                                GLib.Variant('(su)' if args else '(s)', (AUTHORITY, *args)), None, 0, 3000, None)

        self.start_request()
        self.agent_registered_at = None
        name('ReleaseName')
        # Nobody waits for this password any more.
        self.assertEqual(self.reader.readline(), b'CANCEL_AUTH\n')
        self.control.sendall(b'OK cancel\n')
        with self.assertRaisesRegex(GLib.Error, 'PolicyKit1.Error.Cancelled'):
            self.finish_request()
        name('RequestName', 0)
        until = time.monotonic() + 4
        while self.agent_registered_at is None and time.monotonic() < until:
            GLib.MainContext.default().iteration(False)
            time.sleep(0.01)
        self.assertIsNotNone(self.agent_registered_at, 'the new polkit has no agent')
        self.request()
        self.control.sendall(b'OK SECRET:' + base64.b64encode('test-only-秘密'.encode()) + b'\n')
        self.assertEqual(self.finish_request(), ())

    def test_response_error(self):
        self.start_request()
        self.control.sendall(b'OK SECRET:' + base64.b64encode(b'error-test-only') + b'\n')
        with self.assertRaisesRegex(GLib.Error, 'PolicyKit1.Error.Failed'):
            self.finish_request()

    def test_password(self):
        self.start_request()
        self.control.sendall(b'OK SECRET:' + base64.b64encode('test-only-秘密'.encode()) + b'\n')
        self.assertEqual(self.finish_request(), ())

    def test_long_messages_leave_room_for_the_question(self):
        self.start_request()
        self.control.sendall(b'OK SECRET:' + base64.b64encode(b'talk-test-only') + b'\n')
        kind, _title, body, _asker = self.reader.readline().split()
        self.assertEqual(kind, b'AUTH')
        text = base64.b64decode(body).decode()
        self.assertTrue(text.startswith('Action: org.example.edit\n'))
        self.assertTrue(text.endswith('秘\n\nSecond code:'), text[-40:])
        self.assertLessEqual(len(text.encode()), 2200)
        self.control.sendall(b'OK cancel\n')
        with self.assertRaisesRegex(GLib.Error, 'PolicyKit1.Error.Cancelled'):
            self.finish_request()

    def test_wrong_password(self):
        self.start_request()
        self.control.sendall(b'OK SECRET:' + base64.b64encode(b'wrong-test-only') + b'\n')
        kind, title, body = self.reader.readline().split()
        self.assertEqual(kind, b'INFO')
        self.assertEqual(base64.b64decode(body), b'Wrong password')
        self.control.sendall(b'OK confirm\n')
        self.assertEqual(self.finish_request(), ())

    def test_broken_idle_channel(self):
        self.start_portal()
        self.control.shutdown(socket.SHUT_RDWR)
        with self.assertRaisesRegex(GLib.Error, 'DBus.Error.Failed'):
            self.conn.call_sync(PORTAL, '/ScreenSaver', 'org.freedesktop.ScreenSaver',
                                'Inhibit', GLib.Variant('(ss)', ('player', 'video')),
                                None, 0, 3000, None)
        self.assertNotEqual(self.portal.wait(timeout=4), 0)

    def test_idle_updates_during_prompt(self):
        self.start_request()

        def saver(method, args):
            return self.conn.call_sync(PORTAL, '/ScreenSaver', 'org.freedesktop.ScreenSaver',
                                       method, args, None, 0, 3000, None).unpack()

        cookie = saver('Inhibit', GLib.Variant('(ss)', ('player', 'video')))
        self.assertEqual(self.reader.readline(), f'IDLE {os.getpid()}\n'.encode())
        saver('UnInhibit', GLib.Variant('(u)', cookie))
        self.assertEqual(self.reader.readline(), b'IDLE\n')
        self.control.sendall(b'OK cancel\n')
        with self.assertRaisesRegex(GLib.Error, 'PolicyKit1.Error.Cancelled'):
            self.finish_request()

    @unittest.skipUnless('accent-color' in GNOME_KEYS, 'needs the GNOME desktop schemas with an accent color')
    def test_only_the_portal_in_use_writes_gnome_settings(self):
        self.start_portal()
        written = []
        for taken in (True, False):
            if not taken:
                self.stop_portal()
            with tempfile.TemporaryDirectory() as home:
                Path(home, 'workspace').mkdir()
                Path(home, 'workspace/config.json').write_text('{"shell": {"accent": "#ff0000"}}')
                mine, child = socket.socketpair()
                with mine, child:
                    env = dict(self.portal_env, WORKSPACE_CONTROL_FD=str(child.fileno()), GSETTINGS_BACKEND='keyfile',
                               XDG_CONFIG_HOME=home, XDG_STATE_HOME=home, XDG_DATA_HOME=home)
                    portal = subprocess.Popen(
                        ['gjs', '-m', Path(__file__).with_name('run-mock-portal.js')], env=env,
                        pass_fds=(child.fileno(),), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                    saved = Path(home, 'glib-2.0/settings/keyfile')
                    until = time.monotonic() + 10
                    while time.monotonic() < until and portal.poll() is None and not saved.exists():
                        time.sleep(0.05)
                    if portal.poll() is None:
                        portal.terminate()
                    portal.wait(timeout=4)
                    written.append(saved.exists())
        self.assertEqual(written, [False, True])

    @unittest.skipUnless('accent-color' in GNOME_KEYS, 'needs the GNOME desktop schemas with an accent color')
    def test_gnome_keeps_its_accent_until_one_is_chosen(self):
        self.start_portal()
        self.stop_portal()

        def owned():
            return self.conn.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
                                       'NameHasOwner', GLib.Variant('(s)', (PORTAL,)), None, 0, 3000, None).unpack()[0]

        def wait(done):
            until = time.monotonic() + 10
            while time.monotonic() < until and not done():
                time.sleep(0.05)
            return done()

        self.assertTrue(wait(lambda: not owned()))
        with tempfile.TemporaryDirectory() as home:
            config = Path(home, 'workspace/config.json')
            config.parent.mkdir()
            config.write_text('{"shell": {}}')
            saved = Path(home, 'glib-2.0/settings/keyfile')
            saved.parent.mkdir(parents=True)
            saved.write_text("[org/gnome/desktop/interface]\naccent-color='purple'\n")
            mine, child = socket.socketpair()
            with mine, child:
                env = dict(self.portal_env, WORKSPACE_CONTROL_FD=str(child.fileno()), GSETTINGS_BACKEND='keyfile',
                           XDG_CONFIG_HOME=home, XDG_STATE_HOME=home, XDG_DATA_HOME=home)
                portal = subprocess.Popen(
                    ['gjs', '-m', Path(__file__).with_name('run-mock-portal.js')], env=env,
                    pass_fds=(child.fileno(),), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                try:
                    self.assertTrue(wait(owned))
                    time.sleep(1)  # it writes right after it gets the name
                    self.assertIn("accent-color='purple'", saved.read_text())
                    config.write_text('{"shell": {"accent": "#ff0000"}}')
                    self.assertTrue(wait(lambda: "accent-color='red'" in saved.read_text()))
                finally:
                    portal.terminate()
                    portal.wait(timeout=4)

    @unittest.skipUnless('icon-theme' in GNOME_KEYS, 'needs the GNOME desktop schemas')
    def test_core_hears_the_icon_theme(self):
        def told(name):
            line = self.reader.readline()
            self.assertTrue(line.startswith(b'ICON_THEME'), line)
            self.assertEqual(base64.b64decode(line[len('ICON_THEME'):]).decode(), name)

        with tempfile.TemporaryDirectory() as home:
            saved = Path(home, 'glib-2.0/settings/keyfile')
            saved.parent.mkdir(parents=True)

            def choose(name):
                new = saved.with_name('new')
                new.write_text(f"[org/gnome/desktop/interface]\nicon-theme='{name}'\n")
                new.rename(saved)

            choose('Mint-Y-Sand')
            settings = {'GSETTINGS_BACKEND': 'keyfile', 'XDG_CONFIG_HOME': home}
            self.start_portal(env={**settings, 'WORKSPACE_TAKES_ICON_THEME': '1'})
            told('Mint-Y-Sand')
            choose('breeze')
            told('breeze')
            # Every app can write this setting. It must stay one line of this kind.
            choose(r'a\nFULL Zm9v')
            told('a\nFULL Zm9v')
            choose('a' * 300)
            told('')
            # A Core from before an update answers what it does not know, and would
            # take that answer for the next question's.
            self.stop_portal()
            self.start_portal(env=settings)
            self.assertEqual(select.select([self.control], [], [], 0.5)[0], [], 'a line for an older Core')

    def test_one_screenshot_question_at_a_time(self):
        self.start_portal()
        self.loop = GLib.MainLoop()
        answers = []

        def ask():
            def complete(conn, result):
                try:
                    answers.append(conn.call_finish(result).unpack())
                except GLib.Error as error:
                    answers.append(error.message)
                self.loop.quit()

            self.conn.call(PORTAL, '/org/freedesktop/portal/desktop', 'org.freedesktop.impl.portal.Screenshot',
                           'Screenshot', GLib.Variant('(ossa{sv})', ('/request/one', 'app', '', {})),
                           None, 0, 5000, None, complete)

        ask()
        self.assertTrue(self.reader.readline().startswith(b'CONFIRM '))
        ask()
        self.loop.run()
        self.assertEqual(answers, [(2, {})])  # refused
        self.assertEqual(select.select([self.control], [], [], 0.3)[0], [], 'a second line for Core')
        self.control.sendall(b'OK cancel\n')
        self.loop.run()
        self.assertEqual(answers[1:], [(1, {})])
        ask()
        self.assertTrue(self.reader.readline().startswith(b'CONFIRM '))
        self.control.sendall(b'OK cancel\n')
        self.loop.run()
        self.assertEqual(answers[2:], [(1, {})])

    def test_user_cancel(self):
        self.start_request(program=None)
        self.control.sendall(b'OK cancel\n')
        with self.assertRaisesRegex(GLib.Error, 'PolicyKit1.Error.Cancelled'):
            self.finish_request()

    def test_authority_cancel(self):
        self.start_request()
        self.conn.call_sync(self.sender, self.path, AGENT, 'CancelAuthentication',
                            GLib.Variant('(s)', ('test-cookie',)), None, 0, 3000, None)
        self.assertEqual(self.reader.readline(), b'CANCEL_AUTH\n')
        self.control.sendall(b'OK cancel\n')
        with self.assertRaisesRegex(GLib.Error, 'PolicyKit1.Error.Cancelled'):
            self.finish_request()

    def test_multibyte_context_truncation(self):
        self.start_portal()
        long_program = '/bin/' + ('秘' * 100)
        params = GLib.Variant('(sssa{ss}sa(sa{sv}))', (
            'org.example.edit', 'Edit settings', '',
            {'program': long_program},
            'test-cookie', [('unix-user', {'uid': GLib.Variant('u', os.getuid())})]))
        self.loop = GLib.MainLoop()

        def complete(conn, result):
            self.result = result
            self.loop.quit()

        self.conn.call(self.sender, self.path, AGENT, 'BeginAuthentication', params,
                       None, 0, 5000, None, complete)
        kind, _title, body = self.reader.readline().split()
        self.assertEqual(kind, b'AUTH')
        lines = base64.b64decode(body).decode().splitlines()
        self.assertTrue(lines[1].startswith('Program: /bin/'))
        self.assertTrue(lines[1].endswith('...'))
        prefix = lines[1].removeprefix('Program: ').removesuffix('...')
        self.assertLessEqual(len(prefix.encode()), 180)
        self.assertEqual(prefix, '/bin/' + ('秘' * 58))
        self.control.sendall(b'OK cancel\n')
        with self.assertRaisesRegex(GLib.Error, 'PolicyKit1.Error.Cancelled'):
            self.finish_request()


if __name__ == '__main__':
    unittest.main()
