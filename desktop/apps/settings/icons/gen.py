#!/usr/bin/env python3
"""The six icons of the categories: two layers with a soft gradient, no outlines, as the icons of
Filespace. Writes the SVG files and the PNG pictures that the app takes in. Needs rsvg-convert."""

import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent
# (back from, back to, front from, front to), the colors of the folders of Filespace
COLORS = {
    'blue': ('#1769c6', '#004288', '#48b7f6', '#005db9'),
    'teal': ('#1b7585', '#034b57', '#54c2c8', '#026979'),
    'green': ('#197a31', '#004e18', '#86c06a', '#006e25'),
    'orange': ('#d24d1a', '#962f01', '#ff9e52', '#c44002'),
    'purple': ('#7b1aa3', '#4a0066', '#c878e0', '#6f0196'),
    'slate': ('#51677d', '#2c4154', '#97abb9', '#465c71'),
}
WHITE = 'fill="#fff" fill-opacity=".92"'
BACK, FRONT = 'fill="url(#back)"', 'fill="url(#front)"'


def gear(cx, cy, outer, inner, teeth):
    from math import cos, pi, sin
    points = []
    for n in range(teeth):
        for part, radius in ((0.00, inner), (0.14, outer), (0.44, outer), (0.58, inner)):
            angle = (n + part) / teeth * 2 * pi - pi / 2 - 0.29 * pi / teeth
            points.append(f'{cx + radius * cos(angle):.1f} {cy + radius * sin(angle):.1f}')
    return 'M' + 'L'.join(points) + 'Z'


ICONS = {
    # a globe with its lines
    'network': ('blue', f'''<circle {BACK} cx="64" cy="64" r="54"/>
  <path {FRONT} d="M64 10C82 24 92 43 92 64S82 104 64 118C46 104 36 85 36 64S46 24 64 10Z"/>
  <g fill="none" stroke="#fff" stroke-opacity=".9" stroke-width="7" stroke-linecap="round">
    <path d="M64 13C50 26 42 44 42 64S50 102 64 115C78 102 86 84 86 64S78 26 64 13ZM17 46H111M17 82H111"/></g>'''),
    # a screen with hills on it, on its foot
    'desktop': ('purple', f'''<path {BACK} d="M50 92H78L84 114A5 5 0 0 1 79 120H49A5 5 0 0 1 44 114Z"/>
  <rect {FRONT} x="8" y="14" width="112" height="84" rx="12"/>
  <path {WHITE} d="M18 86L46 56Q50 52 54 56L68 70L82 58Q86 55 90 58L110 78V80Q110 88 102 88H22Q18 88 18 86Z"/>
  <circle {WHITE} cx="92" cy="36" r="9"/>'''),
    # headphones
    'devices': ('orange', f'''<path {BACK} d="M16 78V64C16 36 37 16 64 16S112 36 112 64V78H97V64C97 45 83 31 64 31S31 45 31 64V78Z"/>
  <rect {FRONT} x="12" y="66" width="32" height="48" rx="13"/>
  <rect {FRONT} x="84" y="66" width="32" height="48" rx="13"/>'''),
    # a speech bubble with a spark
    'ai': ('teal', f'''<path {BACK} d="M54 12H104A16 16 0 0 1 120 28V64A16 16 0 0 1 104 80H100V92Q100 97 96 94L78 80H54A16 16 0 0 1 38 64V28A16 16 0 0 1 54 12Z"/>
  <path {FRONT} d="M24 38H76A16 16 0 0 1 92 54V88A16 16 0 0 1 76 104H52L30 119Q26 121 26 116V104H24A16 16 0 0 1 8 88V54A16 16 0 0 1 24 38Z"/>
  <path {WHITE} d="M50 50Q54 67 71 71Q54 75 50 92Q46 75 29 71Q46 67 50 50Z"/>'''),
    # a shield with a check mark
    'safety': ('green', f'''<path {BACK} d="M64 8L112 26V60C112 90 92 110 64 121C36 110 16 90 16 60V26Z"/>
  <path {FRONT} d="M64 22L100 36V60C100 82 86 98 64 107C42 98 28 82 28 60V36Z"/>
  <path fill="none" stroke="#fff" stroke-opacity=".95" stroke-width="11" stroke-linecap="round" stroke-linejoin="round" d="M46 63L59 76L84 50"/>'''),
    # a gear
    'system': ('slate', f'''<path {BACK} d="{gear(64, 64, 57, 45, 8)}"/>
  <circle {FRONT} cx="64" cy="64" r="34"/>
  <circle {WHITE} cx="64" cy="64" r="13"/>'''),
}

for name, (color, shapes) in ICONS.items():
    back_from, back_to, front_from, front_to = COLORS[color]
    gradient = lambda ident, a, b: (
        f'<linearGradient id="{ident}" gradientUnits="userSpaceOnUse" x1="8" y1="40" x2="120" y2="80">'
        f'<stop stop-color="{a}"/><stop offset="1" stop-color="{b}"/></linearGradient>')
    svg = (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 128" width="128" height="128">\n'
           f'  <defs>\n    {gradient("back", back_from, back_to)}\n    {gradient("front", front_from, front_to)}\n'
           f'  </defs>\n  {shapes}\n</svg>\n')
    (HERE / f'{name}.svg').write_text(svg)
    subprocess.run(['rsvg-convert', '-w', '128', '-h', '128', '-o', HERE / f'{name}.png', HERE / f'{name}.svg'], check=True)
