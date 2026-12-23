#!/usr/bin/env python3
"""Writes the desktop's own sounds. No recordings, only sine waves.

    render-sounds.py [FOLDER]    (needs ffmpeg with libvorbis)
"""
import math
import struct
import subprocess
import sys
from pathlib import Path

RATE = 48000
# As loud as the sounds of the freedesktop theme.
PEAK = 0.17
G4, C5, G5 = 392.0, 523.25, 783.99
# Overtones as (times the note, level).
SOFT = ((1, 1), (2, .18), (3, .05))
GLASS = ((1, 1), (2.76, .22), (5.4, .06))
# Each note: start in seconds, pitch, length in seconds, level.
SOUNDS = {
    'alert': (.5, SOFT, [(0, G4, .22, .8), (.075, C5, .38, 1)]),
    'device-added': (.7, GLASS, [(0, C5, .35, .8), (.11, G5, .55, 1)]),
    'device-removed': (.7, GLASS, [(0, G5, .35, .8), (.11, C5, .55, 1)]),
}


def render(length, overtones, notes):
    out = [0.0] * int(length * RATE)
    for start, pitch, duration, level in notes:
        first = int(start * RATE)
        for i in range(min(int(duration * RATE), len(out) - first)):
            t = i / RATE
            fade = min(1, t / .004) * math.exp(-5.5 * t / duration) * min(1, (duration - t) / .01)
            out[first + i] += level * fade * sum(
                a * math.exp(-6 * t * k) * math.sin(math.tau * k * pitch * t) for k, a in overtones)
    loudest = max(map(abs, out))
    return b''.join(struct.pack('<h', round(s / loudest * PEAK * 32767)) for s in out)


folder = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).resolve().parent.parent / 'sounds'
for name, sound in SOUNDS.items():
    subprocess.run(['ffmpeg', '-v', 'error', '-y', '-f', 's16le', '-ar', str(RATE), '-ac', '1', '-i', '-',
                    '-map_metadata', '-1', '-fflags', '+bitexact', '-flags:a', '+bitexact',
                    '-c:a', 'libvorbis', '-q:a', '5', folder / f'{name}.ogg'], input=render(*sound), check=True)
