"""Exercise both interfaces on a new bus with a stand-in for the portal frontend."""
import os
from pathlib import Path
import select
import subprocess
import sys
import tempfile
import unittest

from gi.repository import Gio, GLib

SAVER = 'org.freedesktop.ScreenSaver'
DESKTOP = '/org/freedesktop/portal/desktop'
INHIBIT = 'org.freedesktop.impl.portal.Inhibit'
REQUEST = 'org.freedesktop.impl.portal.Request'


class InhibitTest(unittest.TestCase):
    def setUp(self):
        bus = Gio.TestDBus.new(Gio.TestDBusFlags.NONE)
        bus.up()
        self.addCleanup(bus.down)
        self.address = bus.get_bus_address()
        self.front = self.client()
        self.start_portal()

    def start_portal(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        script = Path(scratch.name) / 'mock.js'
        module = Path(__file__).resolve().parents[1] / 'inhibit.js'
        script.write_text(f"""
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import {{ exportInhibitors }} from '{module.as_uri()}';
const bus = Gio.DBus.session;
exportInhibitors(bus, peer => peer === '{self.front.get_unique_name()}', print);
bus.own_name('org.example.Ready', 0, () => print('ready'), null);
new GLib.MainLoop(null, false).run();
""")
        self.proc = subprocess.Popen(['gjs', '-m', script], stdout=subprocess.PIPE,
                                     env=dict(os.environ, DBUS_SESSION_BUS_ADDRESS=self.address),
                                     bufsize=0)
        self.addCleanup(self.stop, self.proc)
        self.expect('ready')

    def stop(self, proc):
        proc.terminate()
        proc.wait(timeout=4)
        proc.stdout.close()

    def expect(self, line):
        self.assertTrue(select.select([self.proc.stdout], [], [], 4)[0], line)
        self.assertEqual(self.proc.stdout.readline().decode().strip(), line)

    def client(self):
        c = Gio.DBusConnection.new_for_address_sync(
            self.address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT |
            Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
        self.addCleanup(lambda: None if c.is_closed() else c.close_sync(None))
        return c

    def call(self, client, method, args=None, path='/ScreenSaver', iface=SAVER):
        return client.call_sync(SAVER, path, iface, method, args, None, 0, 3000, None).unpack()

    def test_old_cookie_after_restart(self):
        client = self.client()
        args = GLib.Variant('(ss)', ('player', 'video'))
        old = self.call(client, 'Inhibit', args)
        self.proc.terminate()
        self.proc.wait(timeout=4)
        self.start_portal()
        new = self.call(client, 'Inhibit', args)
        with self.assertRaisesRegex(GLib.Error, 'InvalidArgs'):
            self.call(client, 'UnInhibit', GLib.Variant('(u)', old))
        self.call(client, 'UnInhibit', GLib.Variant('(u)', new))

    def test_saver(self):
        a, b = self.client(), self.client()
        args = GLib.Variant('(ss)', ('spoofed name', 'playing'))
        self.assertEqual(self.call(a, 'GetActive'), (False,))
        for name, why in [('x' * 256, ''), ('', 'x' * 1025), ('', 'x' * 4097)]:
            with self.assertRaisesRegex(GLib.Error, 'LimitsExceeded'):
                self.call(a, 'Inhibit', GLib.Variant('(ss)', (name, why)))
        cookie = self.call(a, 'Inhibit', args)
        self.expect(f'IDLE {os.getpid()}')
        other = self.call(b, 'Inhibit', args, '/org/freedesktop/ScreenSaver')
        self.assertNotEqual(cookie, other)
        for wrong in [cookie, (0,)]:
            with self.assertRaisesRegex(GLib.Error, 'InvalidArgs'):
                self.call(b, 'UnInhibit', GLib.Variant('(u)', wrong))
        self.call(a, 'UnInhibit', GLib.Variant('(u)', cookie))
        for _ in range(7):
            self.call(b, 'Inhibit', args)
        with self.assertRaisesRegex(GLib.Error, 'LimitsExceeded'):
            self.call(b, 'Inhibit', args)
        b.close_sync(None)
        self.expect('IDLE')

    def test_limit_for_one_program(self):
        args = GLib.Variant('(ss)', ('player', 'video'))
        clients = [self.client() for _ in range(5)]
        for client in clients[:4]:
            for _ in range(2):
                self.call(client, 'Inhibit', args)
        self.expect(f'IDLE {os.getpid()}')
        # Its connections do not count one by one.
        with self.assertRaisesRegex(GLib.Error, 'LimitsExceeded'):
            self.call(clients[-1], 'Inhibit', args)
        clients[0].close_sync(None)
        self.call(clients[-1], 'Inhibit', args)
        for client in clients[1:]:
            client.close_sync(None)
        self.expect('IDLE')

    def test_global_limit(self):
        holder = '''
import sys
from gi.repository import Gio, GLib
c = Gio.DBusConnection.new_for_address_sync(sys.argv[1], Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT |
    Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
for _ in range(8):
    c.call_sync('org.freedesktop.ScreenSaver', '/ScreenSaver', 'org.freedesktop.ScreenSaver', 'Inhibit',
                GLib.Variant('(ss)', ('player', 'video')), None, 0, 3000, None)
print('held', flush=True)
sys.stdin.read()
'''
        programs = []
        for _ in range(4):
            program = subprocess.Popen([sys.executable, '-c', holder, self.address],
                                       stdin=subprocess.PIPE, stdout=subprocess.PIPE)
            self.addCleanup(program.stdout.close)
            self.addCleanup(program.communicate)
            programs.append(program)
            self.assertEqual(program.stdout.readline(), b'held\n')
            self.expect(' '.join(['IDLE', *(str(p.pid) for p in programs)]))
        with self.assertRaisesRegex(GLib.Error, 'LimitsExceeded'):
            self.call(self.client(), 'Inhibit', GLib.Variant('(ss)', ('player', 'video')))

    def test_portal(self):
        client = self.client()
        owner = client.get_unique_name()[1:].replace('.', '_')
        handle = f'{DESKTOP}/request/{owner}/token'

        def hold(c, flags, at=handle):
            self.call(c, 'Inhibit', GLib.Variant('(ossua{sv})', (at, '', '', flags, {})),
                      DESKTOP, INHIBIT)

        with self.assertRaisesRegex(GLib.Error, 'AccessDenied'):
            hold(client, 8)
        for flags in (0, 1, 2, 9, 10, 13, 24):
            with self.assertRaisesRegex(GLib.Error, 'NotSupported'):
                hold(self.front, flags)
        hold(self.front, 4)
        self.expect('IDLE SLEEP')
        self.call(self.front, 'Close', None, handle, REQUEST)
        self.expect('IDLE')
        hold(self.front, 8)
        self.expect(f'IDLE {os.getpid()}')
        with self.assertRaisesRegex(GLib.Error, 'AccessDenied'):
            self.call(client, 'Close', None, handle, REQUEST)
        self.call(self.front, 'Close', None, handle, REQUEST)
        self.expect('IDLE')
        # The second request of an app that names none gets a longer path.
        hold(self.front, 8)
        self.expect(f'IDLE {os.getpid()}')
        hold(self.front, 4, f'{handle}/cYx_CbhiiRNuHaCxTOlA1A')
        self.expect(f'IDLE {os.getpid()} SLEEP')
        self.call(self.front, 'Close', None, handle, REQUEST)
        self.expect('IDLE SLEEP')
        self.call(self.front, 'Close', None, f'{handle}/cYx_CbhiiRNuHaCxTOlA1A', REQUEST)
        self.expect('IDLE')
        for wrong in [f'{handle}/a/b', f'{DESKTOP}/request/{owner}', f'{DESKTOP}/request/x/token']:
            with self.assertRaisesRegex(GLib.Error, 'InvalidArgs'):
                hold(self.front, 8, wrong)
        hold(self.front, 12)
        self.expect(f'IDLE {os.getpid()} SLEEP')
        client.close_sync(None)
        self.expect('IDLE')


if __name__ == '__main__':
    unittest.main()
