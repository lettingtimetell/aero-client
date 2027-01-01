"""Blocks to quads: a voxel hall plus free boxes and quads, with a lightmap chart for every quad.

World axes: x right, y up, z towards the viewer (the hall runs into -z). One unit is a block.
"""
import numpy as np

# Faces: +x, -x, +y, -y, +z, -z. For each: normal, the axis of u and its sign, the axis of v and
# its sign (v runs down the texture).
FACES = [
    ((1, 0, 0), (2, -1), (1, -1)),
    ((-1, 0, 0), (2, 1), (1, -1)),
    ((0, 1, 0), (0, 1), (2, 1)),
    ((0, -1, 0), (0, 1), (2, -1)),
    ((0, 0, 1), (0, 1), (1, -1)),
    ((0, 0, -1), (0, -1), (1, -1)),
]
BLOCK, EMIT, SCREEN, FLOOR, WINDOW, LINE, GLASS = range(7)
SOLID, CUTOUT, BLEND = 0, 1, 2


class Layers:
    """The 16x16 layers of the texture array: rectangles of vanilla textures."""

    def __init__(self, paths, jar):
        self.paths, self.jar, self.specs, self.index, self.images = paths, jar, [], {}, {}

    def image(self, name):
        from PIL import Image
        if name not in self.images:
            self.images[name] = np.asarray(Image.open(f"{self.jar}/{name}.png").convert("RGBA"))
        return self.images[name]

    def __call__(self, name, rect=(0, 0, 16, 16)):
        if "/" not in name:
            name = "blocks/" + name
        key = (name, tuple(rect))
        if key not in self.index:
            x, y, w, h = rect
            px = self.image(name)[y:y + h, x:x + w].astype(float)
            a = px[..., 3:] / 255
            mean = (px[..., :3] * a).sum((0, 1)) / max(a.sum(), 1e-6)
            self.index[key] = len(self.specs)
            self.specs.append((self.paths.index(f"textures/{name}.png"), *rect, *mean.astype(int)))
        return self.index[key]

    def albedo(self, layer):
        c = np.array(self.specs[layer][5:8]) / 255.0
        return np.where(c <= 0.04045, c / 12.92, ((c + 0.055) / 1.055) ** 2.4)


class Quad:
    __slots__ = ("p", "uv", "n", "layer", "mat", "a", "b", "c", "obj", "size", "kind", "mask", "cell",
                 "chart", "bake")

    def __init__(self, p, uv, n, layer, mat=BLOCK, a=0, b=0, c=0, obj=0, kind=SOLID, mask=3, cell=None,
                 size=None, bake=True):
        self.p, self.uv, self.n = np.asarray(p, float), np.asarray(uv, float), np.asarray(n, float)
        self.layer, self.mat, self.a, self.b, self.c, self.obj = layer, mat, a, b, c, obj
        self.kind, self.mask, self.cell, self.size, self.chart, self.bake = kind, mask, cell, size, None, bake


class Def:
    """A full block: its layer for every face, how it shines and whether light passes it."""

    def __init__(self, sides, top=None, bottom=None, mat=BLOCK, a=0, b=0, emit=(0, 0, 0), front=None,
                 cull=True):
        top = sides if top is None else top
        bottom = top if bottom is None else bottom
        self.faces = [sides, sides, top, bottom, sides, sides]
        for face, layer in (front or {}).items():
            self.faces[face] = layer
        self.mat, self.a, self.b, self.emit, self.cull = mat, a, b, emit, cull


class Hall:
    def __init__(self, lo, hi):
        self.lo, self.hi = np.array(lo), np.array(hi)
        self.ids = np.zeros(self.hi - self.lo, np.int32)
        self.defs = [None]
        self.names = {}
        self.boxes = []  # occluders: (x0, y0, z0, x1, y1, z1)
        self.quads = []
        self.lamps = []  # (pos, rgb power, radius)

    # -- full blocks
    def define(self, name, d):
        self.names[name] = len(self.defs)
        self.defs.append(d)

    def put(self, name, x, y, z):
        i = np.array([x, y, z]) - self.lo
        if (i >= 0).all() and (i < self.ids.shape).all():
            self.ids[tuple(i)] = self.names[name] if name else 0

    def fill(self, name, a, b):
        """Fill the cells from a to b (b not included)."""
        a, b = np.minimum(a, b) - self.lo, np.maximum(a, b) - self.lo
        a, b = np.maximum(a, 0), np.minimum(b, self.ids.shape)
        self.ids[a[0]:b[0], a[1]:b[1], a[2]:b[2]] = self.names[name] if name else 0

    def get(self, x, y, z):
        i = np.array([x, y, z]) - self.lo
        return self.ids[tuple(i)] if (i >= 0).all() and (i < self.ids.shape).all() else 0

    # -- free shapes
    def quad(self, *a, **k):
        q = Quad(*a, **k)
        self.quads.append(q)
        return q

    def box(self, p0, p1, layers, uv=None, faces=range(6), occlude=True, rot=None, **k):
        """A box from p0 to p1 (world). `layers`: one layer, or six. `uv`: per face (u0, v0, u1, v1) in
        sixteenths, else taken from the position as block models do. `rot`: a function on points."""
        a, b = np.asarray(p0, float), np.asarray(p1, float)
        for f in faces:
            normal, (ua, us), (va, vs) = FACES[f]
            layer = layers[f] if isinstance(layers, (list, tuple)) else layers
            if layer is None:
                continue
            axis = int(np.argmax(np.abs(normal)))
            corners, uvs = [], []
            for s, t in ((0, 1), (1, 1), (1, 0), (0, 0)):
                p = np.zeros(3)
                p[axis] = b[axis] if normal[axis] > 0 else a[axis]
                p[ua] = (b if (s == 1) == (us > 0) else a)[ua]
                p[va] = (b if (t == 1) == (vs > 0) else a)[va]
                corners.append(p)
                if uv is not None:
                    r = uv[f] if isinstance(uv, dict) else uv
                    uvs.append(((r[0] + (r[2] - r[0]) * s) / 16, (r[1] + (r[3] - r[1]) * t) / 16))
                else:
                    c = np.floor((a + b) / 2)
                    lu = (p[ua] - c[ua]) if us > 0 else 1 - (p[ua] - c[ua])
                    lv = (p[va] - c[va]) if vs > 0 else 1 - (p[va] - c[va])
                    uvs.append((lu, lv))
            n = np.array(normal, float)
            if rot is not None:
                corners = [rot(c) for c in corners]
                n = rot(np.zeros(3) + n) - rot(np.zeros(3))
            self.quads.append(Quad(corners, uvs, n, layer, **k))
        if occlude and rot is None:
            self.boxes.append((*a, *b))

    # -- meshing
    def mesh_blocks(self):
        """Merge the exposed faces of equal blocks into rectangles."""
        ids, shape = self.ids, self.ids.shape
        cull = np.array([bool(d and d.cull) for d in self.defs])
        solid = cull[ids]
        for f, (normal, (ua, us), (va, vs)) in enumerate(FACES):
            axis = int(np.argmax(np.abs(normal)))
            step = normal[axis]
            other = np.zeros_like(solid)
            src = [slice(None)] * 3
            dst = [slice(None)] * 3
            src[axis] = slice(1, None) if step > 0 else slice(None, -1)
            dst[axis] = slice(None, -1) if step > 0 else slice(1, None)
            other[tuple(dst)] = solid[tuple(src)]
            same = np.zeros_like(solid)
            same[tuple(dst)] = ids[tuple(src)] == ids[tuple(dst)]
            open_ = (ids > 0) & ~other & ~same
            for level in range(shape[axis]):
                take = [slice(None)] * 3
                take[axis] = level
                grid = np.where(open_[tuple(take)], ids[tuple(take)], 0).copy()
                axes = [i for i in range(3) if i != axis]
                if axes != [ua, va]:
                    grid = grid.T
                for u in range(grid.shape[0]):
                    v = 0
                    while v < grid.shape[1]:
                        g = grid[u, v]
                        if not g:
                            v += 1
                            continue
                        # grow along both axes, whichever is longer first
                        best = None
                        for first in (0, 1):
                            w = h = 1
                            for turn in (first, 1 - first):
                                if turn == 0:
                                    while u + w < grid.shape[0] and w < 24 and (grid[u + w, v:v + h] == g).all():
                                        w += 1
                                else:
                                    while v + h < grid.shape[1] and h < 24 and (grid[u:u + w, v + h] == g).all():
                                        h += 1
                            if best is None or w * h > best[0] * best[1]:
                                best = (w, h)
                        w, h = best
                        grid[u:u + w, v:v + h] = 0
                        self.block_quad(f, level, u, v, w, h, self.defs[g])
                        v += h
        return self

    def block_quad(self, f, level, u, v, w, h, d):
        normal, (ua, us), (va, vs) = FACES[f]
        axis = int(np.argmax(np.abs(normal)))
        base = np.zeros(3)
        base[axis] = level + (1 if normal[axis] > 0 else 0) + self.lo[axis]
        u0, v0 = u + self.lo[ua], v + self.lo[va]
        corners, uvs = [], []
        for s, t in ((0, 1), (1, 1), (1, 0), (0, 0)):
            p = base.copy()
            p[ua] = u0 + (w if (s == 1) == (us > 0) else 0)
            p[va] = v0 + (h if (t == 1) == (vs > 0) else 0)
            corners.append(p)
            uvs.append((s * w, t * h))
        self.quads.append(Quad(corners, uvs, normal, d.faces[f], d.mat, d.a, d.b))


def spin(axis, angle, centre):
    """A rotation of points about an axis through `centre`."""
    axis, centre = np.asarray(axis, float), np.asarray(centre, float)
    axis = axis / np.linalg.norm(axis)
    c, s = np.cos(angle), np.sin(angle)
    k = np.array([[0, -axis[2], axis[1]], [axis[2], 0, -axis[0]], [-axis[1], axis[0], 0]])
    m = np.eye(3) + s * k + (1 - c) * (k @ k)
    return lambda p: m @ (np.asarray(p, float) - centre) + centre
