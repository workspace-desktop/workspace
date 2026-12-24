"""python3 pack.py /path/to/character.glb  (requires Pillow).

Little endian. The header has byte offsets into the file and counts for
the nine clips. Each frame has eight local TRS records, signed Q12.
Draw records index a shared array of 16-byte vertices and u16 indices.
"""
import io
import json
from pathlib import Path
import struct
import sys
from PIL import Image

source = Path(sys.argv[1]).read_bytes()
assert source[:4] == b'glTF'
end = 20 + struct.unpack_from('<I', source, 12)[0]
doc = json.loads(source[20:end])
data = source[end + 8:]


def view(i):
    v = doc['bufferViews'][i]
    assert 'byteStride' not in v
    start = v.get('byteOffset', 0)
    return data[start:start + v['byteLength']]


def read(i):
    a = doc['accessors'][i]
    fmt = {5126: 'f', 5123: 'H', 5125: 'I'}[a['componentType']]
    width = {'VEC3': 3, 'VEC4': 4, 'VEC2': 2, 'SCALAR': 1}[a['type']]
    start = a.get('byteOffset', 0)
    values = list(struct.iter_unpack('<' + fmt * width, view(a['bufferView'])[start:]))
    assert len(values) == a['count']
    return values


def quantize(values, k):
    return [round(x * k) for x in values]


nodes = [0, 1, 2, 3, 10, 14, 15, 17]
motion = bytearray()
counts = []
clips = {a['name']: a for a in doc['animations']}
for name in ['idle', 'listening-in', 'listening', 'thinking', 'working',
             'done', 'put-away', 'look', 'open']:
    clip = clips[name]
    tracks = {}
    for channel in clip['channels']:
        sampler = clip['samplers'][channel['sampler']]
        target = channel['target']
        if target['path'] != 'weights':  # Duplicated by LightLevel.
            tracks[target['node'], target['path']] = read(sampler['output'])
    frames = max(map(len, tracks.values()))
    counts.append(frames)
    for frame in range(frames):
        for node in nodes:
            for path in ['translation', 'rotation', 'scale']:
                keys = tracks[node, path]
                assert len(keys) == frames or keys[0] == keys[1]
                values = keys[frame if len(keys) == frames else 0]
                motion.extend(struct.pack('<' + 'h' * len(values), *quantize(values, 4096)))

vertices, indices, draws = bytearray(), bytearray(), bytearray()
# Bake the stationary hardware into its parent, with the translucent guide last.
for node, parent in [(4, 2), *((i, 3) for i in [5, 6, 7, 8, 9, 11, 12, 13]),
                     (14, 5), (15, 6), (16, 6), (10, 4)]:
    obj = doc['nodes'][node]
    mesh = doc['meshes'][obj['mesh']]
    first = mesh['primitives'][0]
    attributes = first['attributes']
    base = len(vertices) // 16
    positions = read(attributes['POSITION'])
    zeros = [(0, 0)] * len(positions)
    uv = read(attributes['TEXCOORD_0']) if 'TEXCOORD_0' in attributes else zeros
    morph = read(first['targets'][0]['POSITION']) if 'targets' in first else zeros
    for p, n, tex, shift in zip(positions, read(attributes['NORMAL']), uv, morph):
        if node in [11, 12, 13]:
            assert obj['rotation'][:3] == [-0.5, 0.5, -0.5]
            p = [a + b for a, b in zip((p[2], -p[0], -p[1]), obj['translation'])]
            n = n[2], -n[0], -n[1]
        vertices.extend(struct.pack('<3h3bx2h2b', *quantize(p, 16384),
                                    *quantize(n, 127), *quantize(tex, 8192),
                                    *quantize(shift[:2], 2048)))
    for primitive in mesh['primitives']:
        assert primitive['attributes']['POSITION'] == attributes['POSITION']
        ids = read(primitive['indices'])
        draws.extend(struct.pack('<BBH', parent, primitive['material'], len(ids)))
        for i, in ids:
            indices.extend(struct.pack('<H', base + i))

brush = Image.open(io.BytesIO(view(doc['images'][0]['bufferView'])))
assert brush.size == (128, 512)
blocks = [motion, draws, vertices, indices, brush.getchannel('G').tobytes()]
offsets = [4 * len(blocks) + 2 * len(counts)]
for block in blocks[:-1]:
    offsets.append(offsets[-1] + len(block))
header = struct.pack('<5I9H', *offsets, *counts)
Path(__file__).with_name('w.bin').write_bytes(header + b''.join(blocks))
