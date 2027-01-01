"""The scene file: tagged parts, pictures as PNG (see `SceneData::read` in expo.rs)."""
import io
import struct

import numpy as np
from PIL import Image


def png(a):
    out = io.BytesIO()
    Image.fromarray(np.ascontiguousarray(a, np.uint8), "RGBA").save(out, "PNG", optimize=True)
    return out.getvalue()


class File:
    def __init__(self):
        self.parts = [b"EXPO"]
        self.sizes = {}

    def add(self, tag, data):
        self.parts.append(tag.encode() + struct.pack("<I", len(data)) + data)
        self.sizes[tag] = self.sizes.get(tag, 0) + len(data)

    def write(self, path):
        data = b"".join(self.parts)
        with open(path, "wb") as f:
            f.write(data)
        return len(data)


def mesh_part(quads, atlas):
    """24 bytes a vertex, as byte planes of differences to the quad before."""
    n = len(quads)
    v = np.zeros((n, 4), np.dtype([("p", "<i2", 4), ("uv", "<i2", 2), ("lm", "<u2", 2), ("m", "u1", 4),
                                   ("n", "i1", 4)]))
    assert v.dtype.itemsize == 24
    w, h = atlas
    for i, q in enumerate(quads):
        v["p"][i, :, :3] = np.round(q.p * 256)
        v["p"][i, :, 3] = q.obj
        v["uv"][i] = np.clip(np.round(q.uv * 1024), -32768, 32767)
        x, y, tw, th = q.chart
        lm = np.array([(x + 0.5, y + th - 0.5), (x + tw - 0.5, y + th - 0.5), (x + tw - 0.5, y + 0.5),
                       (x + 0.5, y + 0.5)])
        v["lm"][i] = np.round(lm / (w, h) * 65535)
        v["m"][i] = (q.layer, q.mat, q.a, q.b)
        v["n"][i, :, :3] = np.round(q.n * 127)
        v["n"][i, :, 3] = q.c
    raw = v.reshape(-1).view(np.uint8).reshape(n * 4, 24).T  # planes
    grid = raw.reshape(24, n, 4)
    delta = grid.copy()
    delta[:, 1:] = grid[:, 1:] - grid[:, :-1]
    flat = delta.reshape(-1)
    width = 1024
    flat = np.concatenate([flat, np.zeros(-len(flat) % (width * 4), np.uint8)])
    return flat, width


def pack_mesh(quads, atlas):
    # The reader takes the length over 24 for the number of vertices: pad with empty quads until the
    # picture is full.
    n = len(quads)
    cells = 1024 * 4
    size = n * 4 * 24
    rows = -(-size // cells)
    while (rows * cells) % (24 * 4):
        rows += 1
    total = rows * cells // 96
    pad = [quads[-1]] * (total - n)
    flat, width = mesh_part(list(quads) + pad, atlas)
    return png(flat.reshape(-1, width, 4))
