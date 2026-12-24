#!/usr/bin/python3
"""Scripted fd 3 peer for Core tests and disposable nested sessions. No audio."""
import json
import os
import resource
import socket
import time

assert "WAYLAND_DISPLAY" not in os.environ and "DBUS_SESSION_BUS_ADDRESS" not in os.environ
assert resource.getrlimit(resource.RLIMIT_CORE) == (0, 0)
os.set_inheritable(3, False)
sock = socket.socket(fileno=3)
stream = sock.makefile('rb')


def send(kind, **body):
    payload = json.dumps(dict(version=4, turn=turn, kind=kind, body=body)).encode()
    sock.sendall(len(payload).to_bytes(4, 'big') + payload)


earlier = facts = 0
while header := stream.read(4):
    size = int.from_bytes(header, 'big')
    assert 0 < size <= 16384
    msg = json.loads(stream.read(size))
    assert msg['version'] == 4
    turn, kind = msg['turn'], msg['kind']
    if kind == 'Begin':
        model = msg['body']['config']['model']
        if model == 'oversize':
            sock.sendall((16385).to_bytes(4, 'big'))
        elif model == 'crash':
            os._exit(1)
        elif model == 'blocked':
            time.sleep(20)
        elif model == 'broken':
            sock.shutdown(socket.SHUT_RD)
            send('Ready')
            time.sleep(20)
        elif model == 'truncated':
            sock.sendall(b'\x00\x00\x00\x10{')
            break
        else:
            send('Ready')
    elif kind == 'Listen':
        start = msg['body']['startNs']
        if model == 'no-data':
            send('MicrophoneError', reason='noData', device='AVMatrix VC12 4K HDMI Capture')
        else:
            send('Live')
    elif kind == 'Stop':
        assert msg['body']['releaseNs'] >= start
        if model == 'late-close':
            time.sleep(.15)
        if model == 'queued-close':
            send('Level', value=10)
        send('Closed')
        if model in ('question', 'interrupted'):
            send('Transcript', text='What is the capital of France?')
        elif model == 'memory':
            send('Transcript', text='What do you know about me?')
        elif model == 'grammar':
            send('Transcript', text='What workspace am I on?')
        elif model in ('silence','queued-close'):
            send('Silent')
        else:
            send('Transcript', text='Move this window to workspace two.')
    elif kind == 'Mute' and model == 'deaf':
        time.sleep(20)
    elif kind == 'Mute':
        if model == 'late-mute':
            time.sleep(.3)
        send('Muted')
    elif kind in ('Attend', 'Keep'):
        pass
    elif kind == 'Earlier':
        earlier += 1
    elif kind == 'Fact':
        facts += 1
    elif kind == 'Submit' and msg['body']['schema'] == 'settled':
        send('LocalResult', tool='unavailable', arguments={})
    elif kind == 'Submit' and model in ('talk', 'deaf', 'late-mute'):
        # The test answers by itself. Say only how much context came along.
        if msg['body']['transcript'].endswith('?'):
            known = f' {facts} facts' if facts else ''
            send('Text', text=f'{earlier} earlier{known}')
        earlier = facts = 0
    elif kind == 'Submit':
        if model in ('demo', 'delayed'):
            time.sleep(1.6)
        if model in ('question', 'interrupted'):
            send('Text', text='Paris')
            if model == 'interrupted':
                send('Error', code='timeout')
            else:
                send('Result', tool='reply', arguments={'text': 'Paris is the capital of France.'})
        elif model == 'grammar':
            send('LocalResult', tool='workspace_info', arguments={})
        elif model == 'delayed':
            send('Result', tool='switch_workspace', arguments={'number': 2})
        else:
            send('Result', tool='move_focused', arguments={'number': 2})
    elif kind == 'Cancel':
        if model == 'late-cancel':
            time.sleep(3)
        send('Cancelled')
    elif kind == 'Quit':
        break
    else:
        raise ValueError('unexpected command')
