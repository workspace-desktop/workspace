"""Run with python3 tests/voice-nested.py /path/to/the-core /path/to/shots [de|us].

Requires Xvfb, xauth, libXtst, python-dbus, Pillow and the session's GJS
dependencies. All input goes to a private software-rendered X server.
"""
import ctypes as ct
import json
import math
import os
from pathlib import Path
import secrets
import signal
import subprocess as sp
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
FIXTURES = HERE / 'fixtures'
F8, ENTER, TAB = 0xffc5, 0xff0d, 0xff09
ALT, SUPER, PRINT, ESC = 0xffe9, 0xffeb, 0xff61, 0xff1b


def isolate():
    with tempfile.TemporaryDirectory(prefix='voice-nested-') as name:
        root = Path(name)
        for directory in ['run', 'home', 'config/theshell', 'data', 'cache', 'state']:
            (root / directory).mkdir(mode=0o700, parents=True)
        config = root / 'config/theshell'
        (config / 'config.json').write_text(json.dumps({
            'voice': {'enabled': True, 'model': 'demo', 'format': 'tools'},
        }))
        (config / 'workspaces.json').write_text('{"policy":"fixed","count":3}')
        conf = root / 'bus.conf'
        conf.write_text('<busconfig><type>session</type><listen>unix:tmpdir=/tmp</listen>'
                        '<policy context="default"><allow send_destination="*"/>'
                        '<allow receive_sender="*"/><allow own="*"/></policy></busconfig>')
        env = dict(PATH=os.environ['PATH'], HOME=root / 'home', XAUTHORITY=root / 'xauth',
                   VOICE_TEST_ROOT=root,
                   XDG_RUNTIME_DIR=root / 'run', XDG_CONFIG_HOME=root / 'config',
                   XDG_DATA_HOME=root / 'data', XDG_CACHE_HOME=root / 'cache',
                   XDG_STATE_HOME=root / 'state', GTK_A11Y='none', GIO_USE_VFS='local',
                   WAYLAND_DISPLAY='wayland-nonexistent', GSK_RENDERER='cairo',
                   GDK_DEBUG='no-portals', LIBGL_ALWAYS_SOFTWARE='1', GALLIUM_DRIVER='llvmpipe',
                   LP_NUM_THREADS='4', VK_DRIVER_FILES='/nonexistent', LANG='C.UTF-8')
        sp.run(['dbus-run-session', f'--config-file={conf}', '--', sys.executable,
                __file__, '--private', *sys.argv[1:]], env=env, check=True)


def focus_core(lib, display):
    lib.XDefaultRootWindow.restype = ct.c_ulong
    root = lib.XDefaultRootWindow(display)
    parent, unused, count = ct.c_ulong(), ct.c_ulong(), ct.c_uint()
    windows = ct.POINTER(ct.c_ulong)()
    lib.XQueryTree(display, root, ct.byref(unused), ct.byref(parent), ct.byref(windows), ct.byref(count))
    for window in windows[:count.value]:
        name = ct.c_char_p()
        if lib.XFetchName(display, window, ct.byref(name)) and name.value == b'the-core':
            lib.XSetInputFocus(display, window, 1, 0)
            lib.XSync(display, 0)
            return
    raise RuntimeError('No winit window in Xvfb')


def check(start, binary, output, layout='de'):
    import dbus
    from PIL import Image, ImageGrab

    out = Path(output)
    out.mkdir(parents=True, exist_ok=True)
    run = Path(os.environ['XDG_RUNTIME_DIR'])
    if run != Path(os.environ['VOICE_TEST_ROOT']) / 'run' or not (run.parent / 'bus.conf').is_file():
        raise RuntimeError('Expected the private test session')
    number = 200 + secrets.randbelow(30000)
    display = f':{number}'
    if Path(f'/tmp/.X11-unix/X{number}').exists():
        raise RuntimeError('X display already in use')
    sp.run(['xauth', 'add', display, '.', secrets.token_hex(16)], check=True)
    server = start('Xvfb', display, '-screen', '0', '1120x720x24', '-nolisten', 'tcp',
                   '-auth', os.environ['XAUTHORITY'], '-noreset')
    time.sleep(.6)
    if server.poll() is not None:
        raise RuntimeError('Could not start private X server')
    lib, xt = ct.CDLL('libX11.so.6'), ct.CDLL('libXtst.so.6')
    lib.XOpenDisplay.restype = ct.c_void_p
    d = ct.c_void_p(lib.XOpenDisplay(display.encode()))
    if not d.value:
        raise RuntimeError('Could not connect to Xvfb')

    def key(sym, down):
        xt.XTestFakeKeyEvent(d, lib.XKeysymToKeycode(d, sym), int(down), 0)
        lib.XSync(d, 0)

    def tap(sym, duration=.1):
        key(sym, True)
        time.sleep(duration)
        key(sym, False)
        time.sleep(.15)

    def move(x, y):
        xt.XTestFakeMotionEvent(d, 0, int(x), int(y), 0)
        lib.XSync(d, 0)

    def shot(name):
        image = ImageGrab.grab(xdisplay=display)
        image.save(out / f'{name}.png')
        return image

    socket = f'voice-test-{number}'
    shot_stub = run / 'shot-stub'
    shot_stub.write_text('#!/bin/sh\ntouch "$XDG_RUNTIME_DIR/printed"\n')
    shot_stub.chmod(0o700)
    env = dict(DISPLAY=display, XKB_DEFAULT_LAYOUT=layout, THESHELL_BIND_SOCKET=socket,
               THESHELL_ROOT=str(HERE.parents[1]), THESHELL_BACKEND='winit', THESHELL_VOICE_ALLOW_NESTED='1',
               THESHELL_VOICE_BIN=str(FIXTURES / 'voice-peer.py'), THESHELL_WINIT_SIZE='1120x720',
               THESHELL_REDUCED_ANIMATIONS='1', THESHELL_DEV_BUS_SCREENSHOT='1',
               THESHELL_LAUNCHER='/nonexistent', THESHELL_GRID='/nonexistent',
               THESHELL_SHOT=shot_stub, THESHELL_PORTAL='/nonexistent')
    # Winit selects its host backend based on whether this variable exists.
    os.environ.pop('WAYLAND_DISPLAY', None)
    core = start(binary, '--winit', env=env)
    time.sleep(1.6)
    assert core.poll() is None
    focus_core(lib, d)
    bus = dbus.SessionBus()

    def interface(path):
        return dbus.Interface(bus.get_object('org.theshell.Core', '/org/theshell/' + path),
                              'org.theshell.' + path + '1')

    def windows():
        props = dbus.Interface(interface('Windows'), 'org.freedesktop.DBus.Properties')
        return {str(w['title']): (int(w['workspace']), bool(w['focused']))
                for w in props.Get('org.theshell.Windows1', 'Windows')}

    for name in ['Notes', 'Editor']:
        start('gjs', '-m', FIXTURES / 'voice-window.js', name,
              env=dict(WAYLAND_DISPLAY=socket, GDK_BACKEND='wayland'))
        time.sleep(1)
    move(480, 380)
    assert windows()['Editor'] == (0, True)

    # Enter during startup or on the initial button must never approve.
    tap(F8, .35)
    key(ENTER, True)
    time.sleep(1.5)
    key(ENTER, False)
    tap(ENTER)
    time.sleep(.8)
    tap(F8, .35)
    time.sleep(1.8)
    shot('consent')
    tap(TAB)
    tap(ENTER)
    time.sleep(1)
    assert windows()['Editor'] == (0, True)
    key(F8, True)
    time.sleep(.6)
    shot('start')
    move(680, 370)
    xt.XTestFakeButtonEvent(d, 1, 1, 0)
    # Submit 1,000 motions per second. The compositor samples the drag.
    started = time.monotonic()
    for i in range(9000):
        theta = math.tau * i / 9000
        move(485 + 195 * math.cos(theta), 370 + 110 * math.sin(theta))
        remaining = started + (i + 1) / 1000 - time.monotonic()
        if remaining > 0:
            time.sleep(remaining)
    print(layout, interface('Diagnostics').GetStats(), flush=True)
    xt.XTestFakeButtonEvent(d, 1, 0, 0)
    lib.XSync(d, 0)
    time.sleep(.2)
    ink = shot('ink')
    path = Path(interface('Core').Screenshot('voice-clean'))
    for _ in range(100):
        if path.is_file():
            break
        time.sleep(.02)
    clean = Image.open(path).convert('RGB')
    clean.save(out / 'clean.png')
    key(F8, False)
    time.sleep(.6)
    shot('transcript')
    time.sleep(1.6)
    shot('moved')
    # Both the accent stroke and the status background must be live-only.
    live_colors = {c: n for n, c in ink.convert('RGB').getcolors(1120 * 720)}
    clean_colors = {c for _, c in clean.getcolors(1120 * 720)}
    assert live_colors.get((64, 171, 255), 0) > 500
    assert (64, 171, 255) not in clean_colors
    # The stroke ends above this area. Check the panel without assuming a theme.
    from PIL import ImageChops
    panel = (380, 545, 740, 670)
    delta = ImageChops.difference(ink.convert('RGB').crop(panel), clean.crop(panel))
    assert sum(max(pixel) > 8 for pixel in delta.getdata()) > 10000
    clicks = {name: int((run / f'{name}.clicks').read_text()) for name in ['Notes', 'Editor']}
    print('Clicks', clicks, 'windows', windows())
    assert clicks == {'Editor': 0, 'Notes': 0}
    assert windows() == {'Editor': (1, False), 'Notes': (0, True)}
    assert not (run / 'leaked-key').exists()

    # Typing during a pending move must leave Notes on the first workspace.
    tap(F8, .45)
    tap(ord('a'))
    time.sleep(1.7)
    assert windows()['Notes'] == (0, True)
    key(F8, True)
    time.sleep(.4)
    tap(PRINT)
    key(F8, False)
    time.sleep(.25)
    assert (run / 'printed').is_file()
    key(ALT, True)
    tap(TAB)
    key(ALT, False)
    assert (run / 'alt-tab').read_text() == 'Notes'
    overview = dbus.Interface(interface('Overview'), 'org.freedesktop.DBus.Properties')
    for stage in (1, 2):
        tap(SUPER, .05)
        assert overview.Get('org.theshell.Overview1', 'State') == stage
    tap(ESC)
    print('Typing cancelled the move. Print, Alt+Tab and both Super shortcuts passed.')


if __name__ == '__main__':
    if sys.argv[1:2] != ['--private']:
        isolate()
    else:
        children = []

        def start(*args, env=None):
            proc = sp.Popen(args, env={**os.environ, **(env or {})}, start_new_session=True)
            children.append(proc)
            return proc

        try:
            check(start, *sys.argv[2:])
        finally:
            for proc in reversed(children):
                if proc.poll() is None:
                    os.killpg(proc.pid, signal.SIGTERM)
                    try:
                        proc.wait(2)
                    except sp.TimeoutExpired:
                        os.killpg(proc.pid, signal.SIGKILL)
                        proc.wait()
