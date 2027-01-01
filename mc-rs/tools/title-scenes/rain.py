"""Builds the Rain Garden title scene: its blocks and its baked light.

    blender --background --factory-startup --python rain.py -- --textures DIR --out DIR [--preview PNG] [--samples N]

DIR of --textures is an unpacked `assets/minecraft/textures` of the player's own 1.8.9 jar. It is only read, to know
which texels of a leaf let light through and how bright a block is; no texel goes into the output.

Output (`--out`, normally `crates/mc-render/src/loading_scene/rain`):
  world.png  not a picture: the scene's quads, lamps, camera and rain cover map, packed into an RGBA PNG
  light.png  the light map: R sky light, G the lamps, B the doorway, A the one lamp that blinks (square roots)
`rain.rs` documents the byte layout next to its reader.

Axes: x right, y up, z towards the viewer (right-handed). One unit is one block.
"""
import math
import os
import struct
import sys
import time
import zlib

import numpy as np

ARGS = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []


def arg(name, default=None):
    return ARGS[ARGS.index(name) + 1] if name in ARGS else default


# ------------------------------------------------------------------------------------------------ parameters

# Read by rain.rs (the first 12) and rain.wgsl (all, as F.params).
PARAMS = {
    0: [0.9, 2.75, 11.2, 0.8290],        # eye, tan(half vertical field of view) * 2 at 16:9
    1: [2.6, 2.45, 0.0, 0.0],            # the point looked at, plane height of the mirror
    2: [0.35, 0.10, 0.45, 0.0],          # eye drift amplitude x y z
    3: [0.10, 0.06, 0.0, 0.0],           # target drift amplitude x y
    4: [-20.0, -26.0, 44.0, 44.0],       # rain cover map: x0, z0, width, depth
    5: [0.0, 0.0, 0.0, 0.0],             # filled in: light scales sky, lamps, door, blinking lamp
    6: [0.0, 0.0, 0.0, 0.0],             # the glass roof: x0, x1, height of its low edge, rise per block of z
    7: [0.0, 0.0, 0.0, 0.0],             # the glass roof: z of its low and of its high edge
    8: [0.0, 0.0, 0.0, 0.0],             # the pivot of the wolf's head, its yaw
    9: [0.0, 0.0, 0.0, 0.0],             # pool: water height, x0, x1, 0
    10: [0.0, 0.0, 0.0, 0.0],            # the pivot of its tail
    11: [1.0, 7.0, 0.0, 0.0],            # the stair: x0, x1
    12: [2.7, 1.3, 1.6, 1.1],            # the lawn's hollows, full of water: x, z and half sizes. This one mirrors the door
    13: [-1.1, 2.0, 0.8, 1.35],           # the lamp in the low wall
    14: [4.6, -0.2, 1.7, 0.8],           # the stair's foot
    15: [4.0, 4.0, 1.6, 1.1], 
}
COUNTS = {"ripples": 640, "rain": 6400, "splashes": 480, "drips": 80}

FLAG_CUT = 1          # alpha tested
FLAG_WET = 2          # rain falls on it: puddles, rings
FLAG_TWO_SIDED = 4
FLAG_LEAF = 8         # foliage light: translucent, glints
FLAG_LAMP = 16        # emissive
FLAG_WATER = 32       # the pool
FLAG_FLOOR = 64       # a paved floor: deep puddles
FLAG_GLASS = 128      # the canopy's panes (drawn after everything)
FLAG_MOB = 256
FLAG_GRASS = 512      # the top of a lawn

BONE_NONE, BONE_HEAD, BONE_TAIL = 0, 1, 2

# Tints for vanilla's grey textures (sRGB), by index; rain.wgsl holds the same list.
TINTS = [
    (1.0, 1.0, 1.0),       # 0 none
    (0.36, 0.60, 0.27),    # 1 jungle leaves
    (0.40, 0.58, 0.30),    # 2 oak leaves
    (0.31, 0.50, 0.27),    # 3 dark leaves
    (0.42, 0.77, 0.31),    # 4 grass and ferns: the jar's colour map at a warm, wet place
    (0.38, 0.62, 0.30),    # 5 vine
    (0.22, 0.50, 0.28),    # 6 lily pad
    (0.70, 0.12, 0.10),    # 7 collar
    (0.94, 0.92, 0.965),   # 8 sandstone, a little less yellow
]
T_NONE, T_JUNGLE, T_OAK, T_DARK, T_GRASS, T_VINE, T_LILY, T_COLLAR, T_SAND = range(9)

# ------------------------------------------------------------------------------------------------ quads


class Quads:
    def __init__(self):
        self.p, self.u, self.v = [], [], []     # corner at (u0, v0), edge along u, edge along v
        self.uv, self.tex, self.tint = [], [], []
        self.flags, self.bone, self.sway = [], [], []
        self.res, self.bake_n, self.blink = [], [], []
        self.names = []

    def layer(self, name):
        if name not in self.names:
            self.names.append(name)
        return self.names.index(name)

    def add(self, p, u, v, uv, tex, tint=0, flags=0, bone=0, sway=0, res=(4, 4), bake_n=None):
        self.p.append(p)
        self.u.append(u)
        self.v.append(v)
        self.uv.append(uv)
        self.tex.append(self.layer(tex))
        self.tint.append(tint)
        self.flags.append(flags)
        self.bone.append(bone)
        self.sway.append(sway)
        self.res.append(res)
        self.bake_n.append(bake_n if bake_n is not None else (0.0, 0.0, 0.0))


Q = Quads()

B = "blocks/"
# name -> (side, top, bottom, tint)
BLOCKS = {
    "sand": (B + "sandstone_smooth", B + "sandstone_top", B + "sandstone_top", T_SAND),
    "slab": (B + "stone_slab_side", B + "stone_slab_top", B + "stone_slab_top", 0),
    "stone": (B + "stone", B + "stone", B + "stone", 0),
    "ande": (B + "stone_andesite_smooth",) * 3 + (0,),
    "brick": (B + "stonebrick",) * 3 + (0,),
    "moss": (B + "cobblestone_mossy",) * 3 + (0,),
    "gravel": (B + "gravel",) * 3 + (0,),
    "dirt": (B + "dirt",) * 3 + (0,),
    "dplank": (B + "planks_big_oak",) * 3 + (0,),
    "splank": (B + "planks_spruce",) * 3 + (0,),
    "dlog": (B + "log_big_oak", B + "log_big_oak_top", B + "log_big_oak_top", 0),
    "jlog": (B + "log_jungle", B + "log_jungle_top", B + "log_jungle_top", 0),
    # Lawns: the sides are green where the ground goes on below, as earth would not show through wet grass.
    "grass": (B + "dirt", B + "grass_top", B + "dirt", 0),
    "roofgrass": (B + "grass_top", B + "grass_top", B + "dirt", 0),
    "wallgrass": (B + "sandstone_smooth", B + "grass_top", B + "sandstone_top", T_SAND),
    "books": (B + "bookshelf", B + "planks_oak", B + "planks_oak", 0),
    "slog": (B + "log_spruce", B + "log_spruce_top", B + "log_spruce_top", 0),
    "lj": (B + "leaves_jungle",) * 3 + (T_JUNGLE,),
    "lo": (B + "leaves_oak",) * 3 + (T_OAK,),
    "ld": (B + "leaves_big_oak",) * 3 + (T_DARK,),
}
LEAVES = {"lj", "lo", "ld"}
GRASS = {"grass", "roofgrass", "wallgrass"}
grid = {}         # (x, y, z) -> block name, full cubes
boxes = []        # partial blocks: (x0, y0, z0, x1, y1, z1 in blocks, name, flags)
far = set()       # cells whose faces get less light map detail

# side -> (origin corner at u=0 v=0, u direction, v direction, outward normal), vanilla's cube face layout
FACES = {
    "n": ((1, 1, 0), (-1, 0, 0), (0, -1, 0), (0, 0, -1)),
    "s": ((0, 1, 1), (1, 0, 0), (0, -1, 0), (0, 0, 1)),
    "w": ((0, 1, 0), (0, 0, 1), (0, -1, 0), (-1, 0, 0)),
    "e": ((1, 1, 1), (0, 0, -1), (0, -1, 0), (1, 0, 0)),
    "u": ((0, 1, 0), (1, 0, 0), (0, 0, 1), (0, 1, 0)),
    "d": ((0, 0, 1), (1, 0, 0), (0, 0, -1), (0, -1, 0)),
}

EYE = np.array(PARAMS[0][:3])


def fill(x0, y0, z0, x1, y1, z1, name):
    """Cubes in the half-open range."""
    for x in range(x0, x1):
        for y in range(y0, y1):
            for z in range(z0, z1):
                grid[(x, y, z)] = name


def clear(x0, y0, z0, x1, y1, z1):
    for x in range(x0, x1):
        for y in range(y0, y1):
            for z in range(z0, z1):
                grid.pop((x, y, z), None)


def box(x0, y0, z0, x1, y1, z1, name, flags=0):
    boxes.append((x0, y0, z0, x1, y1, z1, name, flags))


def solid(c):
    b = grid.get(c)
    return b is not None and b not in LEAVES


def face_quad(side, lo, hi, name, flags, res):
    """One face of the box lo..hi with vanilla's texture layout (texels follow the position in the block)."""
    tex_side, tex_top, tex_bottom, tint = BLOCKS[name]
    tex = tex_top if side == "u" else tex_bottom if side == "d" else tex_side
    o, du, dv, n = FACES[side]
    lo, hi = np.array(lo, float), np.array(hi, float)
    size = hi - lo
    p = lo + np.array(o) * size
    u = np.array(du) * size
    v = np.array(dv) * size
    lu, lv = float(np.abs(u).sum()), float(np.abs(v).sum())
    # The texel of the face's first corner, from its place inside its block.
    def start(axis_dir, corner):
        a = int(np.argmax(np.abs(axis_dir)))
        s = axis_dir[a]
        f = corner[a] - math.floor(corner[a] + (1e-6 if s > 0 else -1e-6))
        return f if s > 0 else 1.0 - f if f > 1e-6 else 0.0
    if side in "nsew":
        u0 = start(du, p)
        v0 = start(dv, p)
    else:
        u0 = start(du, p)
        v0 = start(dv, p)
    uv = (round(u0 * 16), round(v0 * 16), round((u0 + lu) * 16), round((v0 + lv) * 16))
    if side == "u":
        flags |= FLAG_WET
        if name in GRASS:
            flags |= FLAG_GRASS | FLAG_FLOOR
    if tex == B + "grass_top":
        tint = T_GRASS
    Q.add(p, u, v, uv, tex, tint, flags, 0, 0, res)


def detail(c, area=1.0):
    d = float(np.linalg.norm(np.array(c) + 0.5 - EYE))
    if d < 16:
        return 6
    if d < 24:
        return 4
    if d < 34:
        return 3
    return 2


def mesh_blocks():
    for (x, y, z), name in grid.items():
        leaf = name in LEAVES
        for side, (_, _, _, n) in FACES.items():
            nb = (x + n[0], y + n[1], z + n[2])
            if solid(nb):
                continue
            if leaf:
                other = grid.get(nb)
                if other in LEAVES:
                    # Vanilla draws the faces between leaves too; keep them near the viewer only.
                    d = np.linalg.norm(np.array([x, y, z]) + 0.5 - EYE)
                    if d > 17:
                        continue
                # Far crowns are closed: their gaps would only sparkle.
                fl = FLAG_LEAF if np.linalg.norm(np.array([x, y, z]) + 0.5 - EYE) > 19 else FLAG_CUT | FLAG_LEAF | FLAG_TWO_SIDED
                bn = np.array(n, float) + np.array([0.0, 0.8, 0.0])
                h = ((x * 7349 + y * 9151 + z * 6151) & 255) / 255.0
                fc = np.array([x, y, z], float)
                o, du, dv, _ = FACES[side]
                Q.add(fc + np.array(o, float), np.array(du, float), np.array(dv, float), (0, 0, 16, 16), BLOCKS[name][0],
                      BLOCKS[name][3], fl, 0, int(40 + 60 * h) if fl & FLAG_CUT else 0, (2, 2),
                      bn / np.linalg.norm(bn))
                continue
            r = detail((x, y, z))
            fl = 0
            if side == "u" and name in ("ande", "slab", "stone", "brick", "sand") and y < 1:
                fl |= FLAG_FLOOR
            if name in GRASS and side in "nsew" and name != "roofgrass":
                if name == "grass" and (y >= 0 or grid.get((nb[0], y - 1, nb[2])) in GRASS):
                    face_quad(side, (x, y, z), (x + 1, y + 1, z + 1), "roofgrass", fl, (r, r))
                    continue
                o, du, dv, _ = FACES[side]
                Q.add(np.array([x, y, z], float) + np.array(o, float) + np.array(n, float) * 0.01, np.array(du, float),
                      np.array(dv, float), (0, 0, 16, 16), B + "grass_side_overlay", T_GRASS, FLAG_CUT | FLAG_LEAF, 0, 0, (r, r))
            face_quad(side, (x, y, z), (x + 1, y + 1, z + 1), name, fl, (r, r))
    for (x0, y0, z0, x1, y1, z1, name, flags) in boxes:
        lo, hi = (x0, y0, z0), (x1, y1, z1)
        c = (math.floor((x0 + x1) / 2), math.floor((y0 + y1) / 2), math.floor((z0 + z1) / 2))
        for side, (_, _, _, n) in FACES.items():
            a = [i for i in range(3) if n[i]][0]
            edge = hi[a] if n[a] > 0 else lo[a]
            if abs(edge - round(edge)) < 1e-6:
                cell = [math.floor((lo[i] + hi[i]) / 2) for i in range(3)]
                cell[a] = round(edge) + (0 if n[a] > 0 else -1)
                if solid(tuple(cell)):
                    continue
            size = [hi[i] - lo[i] for i in range(3) if i != a]
            r = detail(c)
            res = tuple(max(2, min(r, round(r * s) + 1)) for s in size)
            if side in "ew":
                res = (max(2, min(r, round(r * (z1 - z0)) + 1)), max(2, min(r, round(r * (y1 - y0)) + 1)))
            elif side in "ns":
                res = (max(2, min(r, round(r * (x1 - x0)) + 1)), max(2, min(r, round(r * (y1 - y0)) + 1)))
            else:
                res = (max(2, min(r, round(r * (x1 - x0)) + 1)), max(2, min(r, round(r * (z1 - z0)) + 1)))
            face_quad(side, lo, hi, name, flags, res)


def rnd(*k):
    h = 2166136261
    for i in k:
        h = ((h ^ (int(i) & 0xFFFFFFFF)) * 16777619) & 0xFFFFFFFF
        h ^= h >> 13
    h = (h * 0x5BD1E995) & 0xFFFFFFFF
    h ^= h >> 15
    return h / 4294967296.0


def cross(x, y, z, tex, tint, h=1.0, sway=120, jitter=True, scale=1.0):
    """A plant: two crossed quads, as vanilla draws it."""
    jx = (rnd(x * 16, y, z * 16, 1) - 0.5) * 0.5 if jitter else 0.0
    jz = (rnd(x * 16, y, z * 16, 2) - 0.5) * 0.5 if jitter else 0.0
    cx, cz = x + 0.5 + jx, z + 0.5 + jz
    r = 0.45 * scale
    for (dx, dz) in ((r, r), (r, -r)):
        p = (cx - dx, y + h * scale, cz - dz)
        Q.add(p, (2 * dx, 0, 2 * dz), (0, -h * scale, 0), (0, 0, 16, 16), tex, tint,
              FLAG_CUT | FLAG_LEAF | FLAG_TWO_SIDED, 0, sway, (2, 3), (0.0, 1.0, 0.0))


def big_fern(x, y, z, scale=1.0):
    jx = (rnd(x * 16, y, z * 16, 1) - 0.5) * 0.5
    jz = (rnd(x * 16, y, z * 16, 2) - 0.5) * 0.5
    cx, cz = x + 0.5 + jx, z + 0.5 + jz
    r = 0.45 * scale
    for level, tex in ((0, B + "double_plant_fern_bottom"), (1, B + "double_plant_fern_top")):
        for (dx, dz) in ((r, r), (r, -r)):
            Q.add((cx - dx, y + (level + 1) * scale, cz - dz), (2 * dx, 0, 2 * dz), (0, -scale, 0), (0, 0, 16, 16), tex,
                  T_GRASS, FLAG_CUT | FLAG_LEAF | FLAG_TWO_SIDED, 0, 60 + 110 * level, (2, 2), (0.0, 1.0, 0.0))


def vine(side, x, y, z, length):
    """Vines hanging on the face `side` of the block column (x, z), from block y down."""
    o, du, dv, n = FACES[side]
    for k in range(length):
        base = np.array([x, y - k, z], float) + np.array(o, float) + np.array(n, float) * 0.06
        bn = np.array(n, float) + np.array([0.0, 0.5, 0.0])
        Q.add(base, np.array(du, float), np.array(dv, float), (0, 0, 16, 16), B + "vine", T_VINE,
              FLAG_CUT | FLAG_LEAF | FLAG_TWO_SIDED, 0, int(min(200, 30 + 40 * k)), (2, 2), bn / np.linalg.norm(bn))


def lily(x, z, y):
    a = int(rnd(x, z, 5) * 4) * math.pi / 2
    c, s = math.cos(a), math.sin(a)
    cx, cz = x + 0.5 + (rnd(x, z, 6) - 0.5) * 0.4, z + 0.5 + (rnd(x, z, 7) - 0.5) * 0.4
    u = np.array([c, 0, s])
    v = np.array([-s, 0, c])
    p = np.array([cx, y + 0.02, cz]) - u * 0.5 - v * 0.5
    Q.add(p, u, v, (0, 0, 16, 16), B + "waterlily", T_LILY, FLAG_CUT | FLAG_LEAF | FLAG_TWO_SIDED, 3, 0, (3, 3),
          (0.0, 1.0, 0.0))


def tree(x, y, z, height, rx, ry, leaf, log, seed, lean=0.0, wide=False, drape=0.0, density=0.92):
    """A trunk with a rounded crown of leaf blocks."""
    for k in range(height):
        grid[(x, y + k, z)] = log
        if wide:
            for (ax, az) in ((1, 0), (0, 1), (1, 1)):
                grid[(x + ax, y + k, z + az)] = log
    cx, cy, cz = x + (0.5 if wide else 0.0), y + height, z + (0.5 if wide else 0.0)
    R = int(max(rx, ry)) + 2
    for ax in range(-R, R + 1):
        for ay in range(-int(ry) - 1, int(ry) + 2):
            for az in range(-R, R + 1):
                e = (ax / rx) ** 2 + (ay / ry) ** 2 + (az / rx) ** 2
                e += (rnd(x + ax, y + ay, z + az, seed) - 0.5) * 0.35
                # Lumps, so the crown is not a ball.
                e += 0.28 * math.sin(ax * 1.1 + seed) * math.cos(az * 1.3 + seed * 2) + 0.12 * math.sin(ay * 2.0 + seed)
                c = (int(math.floor(cx + ax)), cy + ay, int(math.floor(cz + az)))
                if e < 1.0 and c not in grid and rnd(c[0], c[1], c[2], seed + 3) < density:
                    grid[c] = leaf
    if drape > 0:
        for (c, b) in list(grid.items()):
            if b != leaf or abs(c[0] - cx) > R or abs(c[2] - cz) > R or abs(c[1] - cy) > ry + 2:
                continue
            for side in "nsew":
                n = FACES[side][3]
                nb = (c[0] + n[0], c[1], c[2] + n[2])
                if nb not in grid and rnd(c[0], c[1], c[2], ord(side), seed) < drape * 0.5:
                    vine(side, c[0], c[1], c[2], 1 + int(rnd(c[0], c[2], ord(side), seed + 9) * 5))


# ------------------------------------------------------------------------------------------------ lamps

lamps = []    # (x, y, z, power, nx, ny, nz, kind)  kind 0 lamp, 1 the blinking one, 2 the doorway


def wall_lamp(side, x, y, z, power=1.0, w=6, h=4, blink=False, lift=0.0):
    """A small lamp set into the middle of a block's face: a dark frame and a glowing redstone lamp pane.

    (x, y, z) is the block; the pane is w x h texels.
    """
    o, du, dv, n = (np.array(a, float) for a in FACES[side])
    c = np.array([x, y + lift, z], float) + 0.5 + n * 0.5
    pw, ph = w / 16.0, h / 16.0
    # frame
    fw, fh = pw + 2 / 16, ph + 2 / 16
    p = c - du * fw / 2 - dv * fh / 2 + n * 0.012
    Q.add(p, du * fw, dv * fh, (0, 0, w + 2, h + 2), B + "anvil_base", 0, 0, 0, 0, (2, 2))
    p = c - du * pw / 2 - dv * ph / 2 + n * 0.024
    Q.add(p, du * pw, dv * ph, (5, 6, 5 + w, 6 + h), B + "redstone_lamp_on", 0, FLAG_LAMP, 1 if blink else 0, 0, (2, 2))
    # visor: a thin ledge above the pane
    a = c - du * fw / 2 - dv * fh / 2
    v0, v1 = a, a + du * fw + n * 0.14 + dv * (1 / 16)
    lo, hi = np.minimum(v0, v1), np.maximum(v0, v1)
    visor(lo, hi)
    lamps.append((*(c + n * 0.10), power, *n, 1 if blink else 0))


def visor(lo, hi):
    for side in FACES:
        o, du, dv, n = FACES[side]
        size = hi - lo
        p = lo + np.array(o) * size
        u, v = np.array(du) * size, np.array(dv) * size
        lu, lv = np.abs(u).sum() * 16, np.abs(v).sum() * 16
        Q.add(p, u, v, (0, 0, max(1, round(lu)), max(1, round(lv))), B + "anvil_base", 0, 0, 0, 0, (2, 2))


def lantern(x, y, z, power=1.0):
    """A block of lamp light hanging or standing free (its light goes all around)."""
    s = 5 / 16
    lo = np.array([x - s / 2, y - s / 2, z - s / 2])
    for side in FACES:
        o, du, dv, n = FACES[side]
        Q.add(lo + np.array(o) * s, np.array(du) * s, np.array(dv) * s, (5, 5, 10, 10), B + "redstone_lamp_on", 0, FLAG_LAMP,
              0, 0, (2, 2))
    lamps.append((x, y, z, power, 0, 0, 0, 0))


# ------------------------------------------------------------------------------------------------ the wolf

def rot(axis, a):
    c, s = math.cos(a), math.sin(a)
    if axis == "x":
        return np.array([[1, 0, 0], [0, c, -s], [0, s, c]])
    if axis == "y":
        return np.array([[c, 0, s], [0, 1, 0], [-s, 0, c]])
    return np.array([[c, -s, 0], [s, c, 0], [0, 0, 1]])


def snap(v):
    """The nearest point the world file can hold. Faces that share snapped corners leave no hairline between them."""
    return np.round(np.array(v, float) * 256.0) / 256.0


def model_box(tex, tu, tv, b, pivot, angles, place, bone, tint=0, grow=0.0):
    """A box of an entity model (vanilla's texture layout and rotation order), placed in the world."""
    x, y, z, w, h, d = b
    R = rot("z", angles[2]) @ rot("y", angles[1]) @ rot("x", angles[0])
    x0, y0, z0 = x - grow, y - grow, z - grow
    x1, y1, z1 = x + w + grow, y + h + grow, z + d + grow
    to = lambda *q: place(R @ np.array(q, float) + np.array(pivot, float))
    low = snap(to(x0, y0, z0))
    edges = np.array([snap(to(*q) - to(x0, y0, z0)) for q in ((x1, y0, z0), (x0, y1, z0), (x0, y0, z1))])
    size = np.array([x1 - x0, y1 - y0, z1 - z0])

    def put(corner, du, dv, uv):
        along = lambda v: np.round(np.array(v, float) / size) @ edges
        Q.add(low + along(np.array(corner, float) - (x0, y0, z0)), along(du), along(dv), uv, tex, tint, FLAG_MOB | FLAG_CUT,
              bone, 0, (3, 3))

    # model space: y down, front is -z. Texture layout: right side, front, left side, back in a row, top and bottom above.
    dx, dy, dz = x1 - x0, y1 - y0, z1 - z0
    put((x0, y0, z1), (0, 0, -dz), (0, dy, 0), (tu, tv + d, tu + d, tv + d + h))                              # -x side
    put((x0, y0, z0), (dx, 0, 0), (0, dy, 0), (tu + d, tv + d, tu + d + w, tv + d + h))                        # front
    put((x1, y0, z0), (0, 0, dz), (0, dy, 0), (tu + d + w, tv + d, tu + d + w + d, tv + d + h))                # +x side
    put((x1, y0, z1), (-dx, 0, 0), (0, dy, 0), (tu + d + w + d, tv + d, tu + d + w + d + w, tv + d + h))       # back
    put((x0, y0, z1), (dx, 0, 0), (0, 0, -dz), (tu + d, tv, tu + d + w, tv + d))                               # top
    put((x0, y1, z0), (dx, 0, 0), (0, 0, dz), (tu + d + w, tv, tu + d + w + w, tv + d))                        # bottom


def wolf(px, py, pz, yaw):
    """Vanilla's wolf, sitting, tame, with its red collar. It looks along (sin yaw, -cos yaw)."""
    S = 1 / 16.0
    Ry = rot("y", -yaw)

    def place(m):
        # model space (pixels, y down, feet at 24, front -z) to the world
        q = np.array([m[0] + 1.0, 24.0 - m[1], m[2]]) * S
        q = np.array([-q[0], q[1], q[2]])    # the model is mirrored by vanilla's scale(-1, -1, 1)
        return Ry @ np.array([q[0], q[1], q[2]]) + np.array([px, py, pz])

    t = "entity/wolf/wolf_tame"
    pi = math.pi
    parts = [
        (18, 14, (-4, -2, -3, 6, 9, 6), (0, 18, 0), (pi / 4, 0, 0), 0),
        (21, 0, (-4, -3, -3, 8, 6, 7), (-1, 16, -3), (pi * 2 / 5, 0, 0), 0),
        (0, 18, (-1, 0, -1, 2, 8, 2), (-2.5, 22, 2), (pi * 1.5, 0, 0), 0),
        (0, 18, (-1, 0, -1, 2, 8, 2), (0.5, 22, 2), (pi * 1.5, 0, 0), 0),
        (0, 18, (-1, 0, -1, 2, 8, 2), (-2.49, 17, -4), (5.811947, 0, 0), 0),
        (0, 18, (-1, 0, -1, 2, 8, 2), (0.51, 17, -4), (5.811947, 0, 0), 0),
        (9, 18, (-1, 0, -1, 2, 8, 2), (-1, 21, 6), (1.35, 0, 0), BONE_TAIL),
    ]
    head = (-1, 13.5, -7)
    ha = (0.05, 0.0, 0.0)
    for (u, v, b) in ((0, 0, (-3, -3, -2, 6, 6, 4)), (16, 14, (-3, -5, 0, 2, 2, 1)), (16, 14, (1, -5, 0, 2, 2, 1)),
                      (0, 10, (-1.5, 0, -5, 3, 3, 4))):
        parts.append((u, v, b, head, ha, BONE_HEAD))
    for (u, v, b, pivot, a, bone) in parts:
        model_box(t, u, v, b, pivot, a, place, bone)
    # the collar: the same boxes a hair larger, vanilla's grey collar texture
    for (u, v, b, pivot, a, bone) in parts[:2] + parts[7:8]:
        model_box("entity/wolf/wolf_collar", u, v, b, pivot, a, place, bone, T_COLLAR, 0.1)
    hp = place(np.array(head, float))
    tp = place(np.array([-1.0, 21.0, 6.0]))
    PARAMS[8] = [*hp, yaw]
    PARAMS[10] = [*tp, 0.0]


# ------------------------------------------------------------------------------------------------ the world

POOL_Y = -0.4
X0, X1 = 2, 6             # the stair's treads: X0 <= x < X1
lawn = {}                 # (x, z) -> the height of the grass there
path = set()              # (x, z) of the path's stones


def path_middle(z):
    """The path winds from the viewer's feet to the stair."""
    t = min(max((z + 1.5) / 9.5, 0.0), 1.0)
    return 4.0 - 3.0 * t * t * (3 - 2 * t)


def hollow(x, z):
    """How deep in one of the lawn's puddles a point is: 1 at the middle, 0 at the rim."""
    return max(1.0 - math.hypot((x - a) / rx, (z - b) / rz) for (a, b, rx, rz) in (PARAMS[i] for i in (12, 13, 14, 15)))


def in_pool(x, z):
    """The dark water left of the path, and the arm of it that runs into the opening under the terrace."""
    if z < -1 and -4 - (z + 10) // 4 <= x <= -2:
        return True
    return -12 <= x <= -5 and (x + 7.6) ** 2 / 14 + (z - 0.5) ** 2 / 34 < 1.0 + 0.2 * math.sin(z * 0.9)


def lawn_height(x, z):
    """The garden rises from the path to the terrace in low banks."""
    if x >= 9:
        return 2 + (x >= 12) + (z <= -5)
    if x >= X1 + 1:
        return 0 if z >= -2 else 1 if z >= -4 else 2 if z >= -6 else 3
    if x >= -1:
        return 0 if z >= -3 else 1 if z >= -6 else 2
    h = 0 if z >= -4 else 1 if z >= -7 else 2
    return h + (1 if x < -13 + 2 * math.sin(z * 0.7) else 0)


def world():
    # ---- the garden: grass, the path's stones, the pool
    for x in range(-24, 19):
        for z in range(-9, 14):
            if z <= -1 and X0 - 1 <= x <= X1:
                continue
            if x == -3 and z >= 0:
                continue
            if in_pool(x, z):
                grid[(x, -3, z)] = "gravel" if rnd(x, z, 2) < 0.5 else "dirt"
                continue
            h = lawn_height(x, z)
            off = abs(x + 0.5 - path_middle(z + 0.5))
            if x >= -2 and z >= -1 and off < (1.05 if z < 2 else 0.52):       # two stones wide, one near the viewer
                path.add((x, z))
                grid[(x, -1, z)] = "ande" if rnd(x, z, 14) < 0.2 else "slab"
                continue
            lawn[(x, z)] = h
            for y in range(-3, h - 1):
                grid[(x, y, z)] = "sand" if x == 9 else "dirt"
            grid[(x, h - 1, z)] = "wallgrass" if x == 9 else "grass"
    for x in range(X0, X1):
        path.add((x, -1))
        grid[(x, -1, -1)] = "slab"
    for (x, z) in ((-5, 6), (-13, 3), (-6, -6)):
        if (x, z) in lawn:
            grid[(x, lawn.pop((x, z)), z)] = "moss"
    for x in range(-12, 0, 3):
        for z in range(-14, -1 if x >= -3 else 11, 4):
            Q.add((x, POOL_Y, z), (3, 0, 0), (0, 0, 4), (0, 0, 16, 16), B + "stone", 0, FLAG_WATER | FLAG_WET, 0, 0, (5, 6),
                  (0.0, 1.0, 0.0))
    PARAMS[9] = [POOL_Y, -12.0, 0.0, 0.0]
    PARAMS[11] = [X0, X1, 0.0, 0.0]

    # ---- the low wall on the left, lamps in its inner face
    for z in range(-1, 14):
        for y in (-3, -2, -1):
            grid[(-3, y, z)] = "sand"
        if z > -1:
            box(-3, 0.0, z, -2, 0.5, z + 1, "sand")
            box(-3.0625, 0.5, z, -1.9375, 0.625, z + 1, "roofgrass")
    for z in (0, 4):
        wall_lamp("e", -3, 0, z, 0.9, lift=-0.24)

    # ---- the stair: eight broad slab steps between stepped, overgrown walls
    for k in range(8):
        z = -2 - k
        h = (k + 1) * 0.5
        full = int(math.floor(h))
        for x in range(X0, X1):
            for y in range(-1, full):
                grid[(x, y, z)] = "sand"
            if h - full > 0.1:
                box(x, full, z, x + 1, full + 0.5, z + 1, "slab", FLAG_WET)
            else:
                grid.pop((x, full - 1, z), None)
                box(x, full - 1, z, x + 1, full - 0.5, z + 1, "sand", 0)
                box(x, full - 0.5, z, x + 1, full, z + 1, "slab", FLAG_WET)
        for x in (X0 - 1, X1):
            top = (k + 1) // 2 + 1
            for y in range(-3, top):
                grid[(x, y, z)] = "sand"
            grid[(x, top - 1, z)] = "wallgrass"
    for k in (1, 4, 7):
        z = -2 - k
        y = int(math.floor((k + 1) * 0.5))
        wall_lamp("e", X0 - 1, y, z, 0.9, lift=-0.12)
        wall_lamp("w", X1, y, z, 0.9, blink=(k == 4), lift=-0.12)
    # posts at the stair's foot
    for x in (X0 - 1, X1):
        fill(x, -1, -1, x + 1, 1, 0, "sand")
        box(x - 0.0625, 1.0, -1.0625, x + 1.0625, 1.1875, 0.0625, "slab")

    # ---- the terrace at y = 4 and its retaining wall
    fill(-26, 3, -18, 18, 4, -10, "roofgrass")
    for x in range(-26, 18):
        for y in range(-3, 3):
            for z in range(-11, -9):
                grid[(x, y, z)] = "sand"
        grid[(x, 3, -10)] = "wallgrass"
    clear(X0, 0, -10, X1, 4, -9)
    fill(X0, 3, -16, X1, 4, -9, "slab")
    # a flooded, dark opening under the terrace, with a lantern
    clear(-6, -1, -11, -1, 2, -9)
    fill(-7, -2, -14, 0, -1, -9, "ande")
    fill(-7, -2, -15, 0, 3, -14, "brick")
    for x in range(-26, 18):
        if not X0 - 1 <= x <= X1:
            rail(x, 4, -10)
    lantern(-3.5, 1.2, -11.5, 0.9)
    box(-3.5625, 1.35, -11.5625, -3.4375, 2.0, -11.4375, "dplank")

    # ---- the house on the terrace, grass on its roof, the lit doorway on the stair's axis
    H0, H1 = -1, 10
    for x in range(H0, H1):
        for y in range(4, 8):
            for z in range(-17, -15):
                grid[(x, y, z)] = "sand"
        box(x, 7.75, -15.0, x + 1, 8.0, -14.75, "slab")
        grid[(x, 8, -16)] = "roofgrass"
        grid[(x, 8, -17)] = "roofgrass"
    for y in range(4, 8):
        for z in range(-24, -16):
            grid[(H0, y, z)] = "sand"
            grid[(H1 - 1, y, z)] = "sand"
    fill(H0, 7, -24, H1, 8, -16, "slab")
    clear(3, 4, -17, 5, 7, -15)
    for x in (2, 5):
        fill(x, 4, -15, x + 1, 7, -14, "dlog")
    fill(2, 7, -15, 6, 8, -14, "dplank")
    fill(1, 3, -20, 7, 4, -16, "splank")
    fill(1, 4, -21, 7, 8, -20, "books")
    for x in (1, 6):
        fill(x, 4, -20, x + 1, 8, -18, "books")
    fill(0, 4, -20, 1, 8, -16, "splank")
    fill(7, 4, -20, 8, 8, -16, "splank")
    lantern(4.0, 6.3, -18.4, 0.0)
    lamps.pop()
    box(3.9375, 6.45, -18.4625, 4.0625, 7.0, -18.3375, "dplank")
    lamps.append((4.0, 5.9, -17.9, 6.0, 0, 0, 0, 2))
    wall_lamp("s", 0, 6, -16, 1.0)
    wall_lamp("s", 8, 6, -16, 1.0)

    # ---- right: the glass roof over the seat, its posts on the garden wall
    canopy()
    for z in (1, 7):
        box(9.0, 2.0, z - 0.0625, 9.125, 4.0 + 0.36 * (z - 1), z + 0.0625, "splank")
    wall_lamp("w", 9, 1, 2, 1.3, lift=-0.3)
    wall_lamp("w", 9, 1, 8, 1.2, lift=-0.3)
    wall_lamp("w", 9, 1, -2, 1.0, lift=-0.3)
    # two low lamps beside the path
    for (x, z) in ((0.35, -0.4), (5.7, 0.9)):
        box(x - 0.0625, 0.0, z - 0.0625, x + 0.0625, 0.5, z + 0.0625, "splank")
        lantern(x, 0.62, z, 0.55)
        box(x - 0.21875, 0.78125, z - 0.21875, x + 0.21875, 0.84375, z + 0.21875, "splank")
    # the bench
    for z in range(1, 4):
        box(8.0, 0.31, z, 9.0, 0.5, z + 1, "splank")
    for z in (1.0, 3.75):
        box(8.1, 0.0, z, 8.9, 0.31, z + 0.25, "dplank")

    wolf(6.5, 0.0, 3.7, -1.95)

    # ---- trees: one over the pool, the others on the terrace and in the mist behind
    tree(-8, 0, -1, 7, 5.2, 2.3, "lj", "jlog", 1, wide=True, drape=0.5)
    tree(-18, 1, 3, 8, 4.6, 2.8, "lo", "dlog", 2, drape=0.25)
    tree(-10, 4, -18, 6, 3.6, 2.6, "lj", "jlog", 3, drape=0.2)
    tree(-4, 4, -25, 8, 4.0, 3.0, "lo", "dlog", 4)
    tree(-17, 4, -26, 9, 4.5, 3.4, "lj", "jlog", 5)
    tree(14, 3, -4, 7, 3.6, 2.6, "lj", "jlog", 6, drape=0.3)
    tree(13, 4, -15, 6, 3.4, 2.6, "lo", "dlog", 17, drape=0.2)
    tree(10, 4, -27, 9, 4.4, 3.2, "lo", "dlog", 7)
    tree(2, 4, -35, 11, 4.8, 3.6, "lj", "jlog", 8)
    tree(19, 4, -22, 9, 4.4, 3.2, "lo", "dlog", 9)
    tree(-10, 4, -39, 12, 5.0, 3.8, "ld", "dlog", 10)
    tree(-24, 4, -37, 13, 5.4, 4.0, "ld", "dlog", 11)
    tree(12, 4, -42, 13, 5.4, 4.0, "ld", "dlog", 12)
    tree(24, 4, -37, 13, 5.4, 4.0, "ld", "dlog", 13)
    tree(-33, 4, -50, 16, 6.4, 4.6, "ld", "dlog", 14)
    tree(-2, 4, -54, 15, 6.0, 4.4, "ld", "dlog", 15)
    tree(33, 4, -52, 17, 6.6, 4.6, "ld", "dlog", 16)
    fill(-46, 3, -60, 44, 4, -18, "roofgrass")
    plants()


def rail(x, y, z):
    """A dark oak fence: a post on every other block, two rails."""
    if x % 2 == 0:
        box(x + 0.375, y, z + 0.375, x + 0.625, y + 1.0, z + 0.625, "dplank")
        spans = ((x, x + 0.375), (x + 0.625, x + 1.0))
    else:
        spans = ((x, x + 1.0),)
    for (a, b) in spans:
        box(a, y + 0.375, z + 0.4375, b, y + 0.5625, z + 0.5625, "dplank")
        box(a, y + 0.75, z + 0.4375, b, y + 0.9375, z + 0.5625, "dplank")


def beam(a, b, w, h, name):
    """A straight beam of w x h between two points, block texels along its length."""
    a, b = np.array(a, float), np.array(b, float)
    d = b - a
    length = float(np.linalg.norm(d))
    t = d / length
    side = np.cross(t, (0, 1, 0))
    side /= np.linalg.norm(side)
    up = np.cross(side, t)
    tex = BLOCKS[name][0]
    n = max(1, int(math.ceil(length)))
    at = [min(length, k) for k in range(n + 1)]
    points = [snap(a + t * d) for d in at]
    half_w, half_h = snap(side * w / 2), snap(up * h / 2)
    for k in range(n):
        for (off, across, sz) in ((half_w, half_h, h), (-half_w, -half_h, h), (half_h, -half_w, w), (-half_h, half_w, w)):
            # u along the beam, v across it
            p = points[k] + off + across
            uu, vv = points[k + 1] - points[k], -2 * across
            if np.dot(np.cross(vv, uu), off) < 0:
                p, uu = p + uu, -uu
            Q.add(p, uu, vv, (0, 0, round((at[k + 1] - at[k]) * 16), round(sz * 16)), tex, 0, 0, 0, 0, (3, 2))
    for (end, dirn, across) in ((points[0], -t, half_w), (points[-1], t, -half_w)):
        p = end + across + half_h
        uu, vv = -2 * across, -2 * half_h
        if np.dot(np.cross(vv, uu), dirn) < 0:
            p, uu = p + uu, -uu
        Q.add(p, uu, vv, (0, 0, round(w * 16), round(h * 16)), tex, 0, 0, 0, 0, (2, 2))


def canopy():
    """The slanted glass roof: panes of one block between dark beams. It falls away from the viewer, so the water runs
    down it towards the stair and drips off its low edge."""
    x0, x1, y_lo, rise = 3.0, 9.0, 4.05, 0.36
    z0, z1 = 1.0, 13.0
    PARAMS[6] = [x0, x1, y_lo, rise]
    PARAMS[7] = [z0, z1, 0.0, 0.0]
    slope = np.array([0.0, rise * (z1 - z0), z1 - z0])
    length = float(np.linalg.norm(slope))
    s = slope / length
    n = np.array([0.0, s[2], -s[1]])
    at = lambda z: y_lo + rise * (z - z0)
    for x in (x0, 5.0, 7.0):
        beam((x, y_lo, z0), (x, at(z1), z1), 0.125, 0.1875, "splank")
    beam((x0 - 0.0625, y_lo - 0.02, z0), (x1 + 0.125, y_lo - 0.02, z0), 0.1875, 0.25, "splank")
    for z in (3.0, 6.0, 9.0):
        beam((x0, at(z) - 0.03, z), (x1, at(z) - 0.03, z), 0.0625, 0.125, "splank")
    # panes: u along x, v down the slope
    steps = 13
    rows = [snap(np.array([0.0, at(z1), z1]) - s * length * k / steps + n * 0.105) for k in range(steps + 1)]
    for k in range(steps):
        for x in range(int(x0), int(x1)):
            Q.add(rows[k] + (x + 1, 0, 0), (-1, 0, 0), rows[k + 1] - rows[k], (0, 0, 16, 16), B + "glass", 0, FLAG_GLASS | FLAG_TWO_SIDED, 0, 0,
                  (2, 2), (0.0, 1.0, 0.0))


def tuft(x, y, z, rows, seed):
    """Short grass: the upper rows of vanilla's tall grass, standing in the ground."""
    a = rnd(x * 16, z * 16, seed) * math.pi
    r = 0.45
    h = rows / 16.0
    for k in (0, 1):
        dx, dz = r * math.cos(a + k * math.pi / 2), r * math.sin(a + k * math.pi / 2)
        Q.add((x - dx, y + h, z - dz), (2 * dx, 0, 2 * dz), (0, -h, 0), (0, 0, 16, rows), B + "tallgrass", T_GRASS,
              FLAG_CUT | FLAG_LEAF | FLAG_TWO_SIDED, 0, 45, (2, 2), (0.0, 1.0, 0.0))


def soft_noise(x, z, seed):
    """Smooth random hills, 0..1, one per unit."""
    ix, iz = math.floor(x), math.floor(z)
    fx, fz = x - ix, z - iz
    fx, fz = fx * fx * (3 - 2 * fx), fz * fz * (3 - 2 * fz)
    a = rnd(ix, iz, seed) * (1 - fx) + rnd(ix + 1, iz, seed) * fx
    b = rnd(ix, iz + 1, seed) * (1 - fx) + rnd(ix + 1, iz + 1, seed) * fx
    return a * (1 - fz) + b * fz


def tall_grass(x, y, z):
    """The two blocks high grass."""
    double_plant(x, y, z, "double_plant_grass_bottom", "double_plant_grass_top", T_GRASS)


def double_plant(x, y, z, bottom, top, tint):
    jx = (rnd(x * 16, y, z * 16, 1) - 0.5) * 0.5
    jz = (rnd(x * 16, y, z * 16, 2) - 0.5) * 0.5
    cx, cz = x + 0.5 + jx, z + 0.5 + jz
    for level, tex in ((0, B + bottom), (1, B + top)):
        for (dx, dz) in ((0.45, 0.45), (0.45, -0.45)):
            Q.add((cx - dx, y + level + 1, cz - dz), (2 * dx, 0, 2 * dz), (0, -1, 0), (0, 0, 16, 16), tex, tint,
                  FLAG_CUT | FLAG_LEAF | FLAG_TWO_SIDED, 0, 60 + 110 * level, (2, 2), (0.0, 1.0, 0.0))


BESIDE_PATH = {(-1, 1): "flower_oxeye_daisy", (-2, 0): "flower_allium", (7, 0): "flower_oxeye_daisy",
               (8, -1): "flower_blue_orchid", (7, -2): "flower_oxeye_daisy"}
FLOWERS = ("flower_oxeye_daisy", "flower_blue_orchid", "flower_allium", "flower_oxeye_daisy")


def plants():
    # ---- the lawns: short between the viewer and the stair, so that the path and the puddles show; wild around that
    for (x, z), h in lawn.items():
        if (x, h, z) in grid:
            continue
        wet = hollow(x + 0.5, z + 0.5)
        r = rnd(x, z, 21)
        seat = 4 <= x <= 8 and 1 <= z <= 7
        mown = -2 <= x <= 8 and z >= -3
        by_lamp = any(abs(x + 0.5 - l[0]) < 1.6 and abs(z + 0.5 - l[2]) < 1.1 and abs(h + 0.5 - l[1]) < 1.2 for l in lamps)
        if mown or by_lamp:
            if r < 0.08 and wet < -0.35 and not seat and not by_lamp and not (x > 2 and z > 3):
                cross(x, h, z, B + ("tallgrass" if r < 0.06 else "fern"), T_GRASS)
            elif (x, z) in BESIDE_PATH:
                cross(x, h, z, B + BESIDE_PATH[(x, z)], 0)
        elif r < 0.34:
            cross(x, h, z, B + "tallgrass", T_GRASS)
        elif r < 0.52:
            cross(x, h, z, B + "fern", T_GRASS)
        elif r < 0.62:
            big_fern(x, h, z)
        elif r < 0.71:
            tall_grass(x, h, z)
        elif r < 0.77:
            cross(x, h, z, B + FLOWERS[int(rnd(x, z, 24) * 4)], 0)
        elif r < 0.80 and x < -5:
            grid[(x, h, z)] = "lj"
        # Short grass: in groups on the mown lawn, with bare turf between them; everywhere on the wild banks.
        d = math.hypot(x + 0.5 - EYE[0], z + 0.5 - EYE[2])
        for k in range(1 if d > 18 else 7 if mown else 3):
            px, pz = x + rnd(x, z, k, 25), z + rnd(x, z, k, 26)
            w = hollow(px, pz)
            if w > 0.10 * rnd(x, z, k, 27):
                continue
            # The banks of the puddles carry more of it.
            rim = 0.24 * max(1.0 - abs(w + 0.12) * 5.0, 0.0)
            if mown and soft_noise(px / 1.25, pz / 1.25, 7) + rim < 0.66:
                continue
            tuft(px, h, pz, 5 + int(rnd(x, z, k, 28) * (2 if mown else 5)), k)      # from five rows on no blade floats
    # grass between the path's stones
    for (x, z) in sorted(path):
        for k in range(2):
            if rnd(x, z, k, 29) < 0.28:
                side = rnd(x, z, k, 30)
                px, pz = (x + 0.02 + (rnd(x, z, k, 31) > 0.5) * 0.96, z + side) if k else (x + side, z + 0.98)
                if hollow(px, pz) < 0.0:
                    tuft(px, 0, pz, 5, k)
    for (x, z) in ((-6, 1), (-7, -1), (-8, 0), (-6, -3), (-9, -2), (-7, 3), (-8, -4), (-10, 1), (-4, -4), (-3, -6), (-9, 4),
                   (-3, -2), (-4, -2), (-5, -5), (-4, -7), (-3, -4)):
        if in_pool(x, z):
            lily(x, z, POOL_Y)
    for z in range(0, 5):
        cross(-3.95, 0.0, z, B + "fern", T_GRASS)
    # the pool's right bank
    tall_grass(-1, 0, -3)
    cross(-1.35, 0.0, -2, B + "fern", T_GRASS)
    cross(-1.2, 1.0, -4, B + "fern", T_GRASS)
    # turf on the low wall
    for z in range(0, 14):
        for k in range(4):
            if soft_noise(z + k * 0.25, k * 0.7, 9) > 0.45:
                tuft(-2.95 + 0.9 * rnd(z, k, 52), 0.625, z + rnd(z, k, 53), 5 + int(rnd(z, k, 54) * 2), k)
    # ---- the terrace, the roof, the walls
    for x in range(-26, 18):
        house = -1 <= x < 10
        if house:
            r = rnd(x, 32)
            if r < 0.25:
                grid[(x, 9, -17)] = "lj" if rnd(x, 33) < 0.7 else "lo"
            elif r < 0.55:
                tall_grass(x, 9, -17)
            (big_fern if rnd(x, 39) < 0.25 else lambda a, b, c: cross(a, b, c, B + "tallgrass", T_GRASS))(x, 9, -16)
            if rnd(x, 34) < 0.6 and not 2 <= x < 6:
                vine("s", x, 7, -16, 1 + int(rnd(x, 35) * 4))
        else:
            r = rnd(x, 36)
            if r < 0.35:
                grid[(x, 4, -13)] = "lj" if rnd(x, 37) < 0.6 else "lo"
            elif r < 0.65:
                big_fern(x, 4, -13)
            else:
                tall_grass(x, 4, -13)
            for z in (-15, -17):
                if rnd(x, z, 38) < 0.4:
                    big_fern(x, 4, z)
        if not X0 <= x < X1:
            cross(x, 4, -11, B + ("tallgrass" if rnd(x, 40) < 0.7 else "fern"), T_GRASS)
            if rnd(x, 41) < 0.6 and not X0 - 1 <= x <= X1:
                vine("s", x, 3, -10, 1 + int(rnd(x, 42) * 3.4))
    for k in range(8):
        for x, side in ((X0 - 1, "w"), (X1, "e")):
            z = -2 - k
            top = (k + 1) // 2 + 1
            if rnd(x, z, 46) < 0.55:
                cross(x, top, z, B + ("tallgrass" if rnd(x, z, 47) < 0.6 else "fern"), T_GRASS)
            else:
                tuft(x + 0.5, top, z + 0.5, 8, 1)
            if rnd(x, z, 48) < 0.5:
                vine(side, x, top - 1, z, 1 + int(rnd(x, z, 49) * 2))
    for (x, side) in ((X0 - 1, "s"), (X1, "s")):
        vine(side, x, 0, -1, 1)
    # over the edge of the garden wall on the right
    for z in range(-9, 14):
        if z in (-2, 2, 8):
            continue
        if rnd(z, 44) < 0.6:
            vine("w", 9, 1, z, 1 + int(rnd(z, 45) * 2))
    for x in (7, 8):
        vine("s", x, 0, -3, 1)
    for (x, z, h) in ((11, -1, 2), (11, 0, 2), (12, 1, 3), (12, 2, 3), (11, -4, 2), (12, -5, 3), (13, 4, 3), (12, 5, 3)):
        for y in range(h, h + 1 + (rnd(x, z, 50) < 0.5)):
            if (x, y, z) not in grid:
                grid[(x, y, z)] = "lo" if rnd(x, z, 51) < 0.5 else "lj"
    for (x, z, h) in ((10, 1, 2), (10, -2, 2), (13, 0, 3)):
        double_plant(x, h, z, "double_plant_syringa_bottom", "double_plant_syringa_top", 0)


# ------------------------------------------------------------------------------------------------ output

def pack_png(path, width, height, rgba):
    """An RGBA8 PNG, each row with the filter that leaves the least."""
    a = np.frombuffer(rgba, np.uint8).reshape(height, width * 4)
    left = np.zeros_like(a)
    left[:, 4:] = a[:, :-4]
    up = np.zeros_like(a)
    up[1:] = a[:-1]
    out = bytearray()
    for y in range(height):
        rows = (a[y], a[y] - left[y], a[y] - up[y])
        cost = [int(np.abs(r.astype(np.int8).astype(np.int32)).sum()) for r in rows]
        k = int(np.argmin(cost))
        out.append(k)
        out += rows[k].tobytes()

    def chunk(kind, data):
        c = struct.pack(">I", len(data)) + kind + data
        return c + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    data = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
    data += chunk(b"IDAT", zlib.compress(bytes(out), 9)) + chunk(b"IEND", b"")
    with open(path, "wb") as f:
        f.write(data)
    return len(data)


def visible(q):
    """Drops quads no camera position can see (from the eye and from its mirror image), and those far off the frame."""
    p = np.array(q.p, float)
    u = np.array(q.u, float)
    v = np.array(q.v, float)
    n = np.cross(v, u)
    n /= np.linalg.norm(n, axis=1)[:, None]
    c = p + u / 2 + v / 2
    r = np.linalg.norm(u, axis=1) / 2 + np.linalg.norm(v, axis=1) / 2
    two = (np.array(q.flags) & FLAG_TWO_SIDED) != 0
    mob = (np.array(q.flags) & FLAG_MOB) != 0
    drift = np.array(PARAMS[2][:3])
    keep = np.zeros(len(p), bool)
    plane = PARAMS[1][2]
    for sx in (-1, 1):
        for sy in (-1, 1):
            for sz in (-1, 1):
                e = np.array(PARAMS[0][:3]) + drift * (sx, sy, sz) * 1.1
                keep |= ((e - p) * n).sum(1) > 0
                m = e.copy()
                m[1] = 2 * plane - m[1]
                keep |= (((m - p) * n).sum(1) > 0) & (c[:, 1] + r > plane)
    keep |= two | mob
    # The frame: as wide as 32:9.
    eye = np.array(PARAMS[0][:3])
    f = np.array(PARAMS[1][:2] + [0.0]) - eye
    f /= np.linalg.norm(f)
    right = np.cross(f, (0, 1, 0))
    right /= np.linalg.norm(right)
    up = np.cross(right, f)
    d = c - eye
    zf = d @ f
    lim_x, lim_y = 1.62, 0.56
    inside = (np.abs(d @ right) < zf * lim_x + r * 2 + 1.2) & (zf > -1.0)
    keep &= inside
    keep &= (np.abs(d @ up) < zf * lim_y + r * 2 + 1.0) | (np.abs((c * (1, -1, 1) - eye) @ up) < zf * lim_y + r * 2 + 1.0)
    return keep


def texture_info(root, name):
    """Loads a texture as linear RGBA floats, top row first."""
    import bpy
    img = bpy.data.images.load(os.path.join(root, name + ".png"))
    w, h = img.size
    a = np.empty(w * h * 4, np.float32)
    img.pixels.foreach_get(a)
    return img, a.reshape(h, w, 4)[::-1]


def cover_map(sel):
    """The height the rain stops at, per eighth... per quarter block, seen from straight above."""
    x0, z0, w, d = PARAMS[4]
    k = 4
    W, D = int(w * k), int(d * k)
    top = np.full((D, W), -6.0)

    def put(ax, az, bx, bz, y):
        i0, i1 = int(math.floor((ax - x0) * k + 0.01)), int(math.ceil((bx - x0) * k - 0.01))
        j0, j1 = int(math.floor((az - z0) * k + 0.01)), int(math.ceil((bz - z0) * k - 0.01))
        i0, j0, i1, j1 = max(i0, 0), max(j0, 0), min(i1, W), min(j1, D)
        if i1 > i0 and j1 > j0:
            top[j0:j1, i0:i1] = np.maximum(top[j0:j1, i0:i1], y)

    for (x, y, z) in grid:
        put(x, z, x + 1, z + 1, y + 1)
    for (ax, ay, az, bx, by, bz, *_rest) in boxes:
        put(ax, az, bx, bz, by)
    roof_x0, roof_x1, y_lo, rise = PARAMS[6]
    roof_z0, roof_z1 = PARAMS[7][:2]
    for j in range(D):
        z = z0 + (j + 0.5) / k
        if roof_z0 < z < roof_z1:
            put(roof_x0, z - 0.125, roof_x1, z + 0.125, y_lo + rise * (z - roof_z0) + 0.15)
    pool = (top < POOL_Y)
    top[pool] = POOL_Y
    return W, D, top


def atlas(res):
    """Shelf-packs the light map tiles; returns origins and the height used."""
    width = 1024
    order = np.argsort([-(h * 100 + w) for (w, h) in res], kind="stable")
    pos = np.zeros((len(res), 2), int)
    x = y = shelf = 0
    for i in order:
        w, h = res[i]
        if x + w > width:
            x, y, shelf = 0, y + shelf, 0
        pos[i] = (x, y)
        x += w
        shelf = max(shelf, h)
    return width, pos, y + shelf


def to_blender(a):
    a = np.asarray(a, float)
    return np.stack([a[..., 0], -a[..., 2], a[..., 1]], -1)


def build_blender(root):
    """The occluders in a Blender scene: one mesh, one material per texture."""
    import bpy
    bpy.ops.wm.read_factory_settings(use_empty=True)
    sc = bpy.context.scene
    n = len(Q.p)
    p, u, v = np.array(Q.p, float), np.array(Q.u, float), np.array(Q.v, float)
    flags = np.array(Q.flags)
    use = np.nonzero((flags & FLAG_WATER) == 0)[0]
    verts = np.stack([p, p + v, p + u + v, p + u], 1)[use]      # counter-clockwise seen from outside
    co = to_blender(verts.reshape(-1, 3))
    me = bpy.data.meshes.new("world")
    m = len(use)
    me.vertices.add(m * 4)
    me.vertices.foreach_set("co", co.astype(np.float32).ravel())
    me.loops.add(m * 4)
    me.loops.foreach_set("vertex_index", np.arange(m * 4, dtype=np.int32))
    me.polygons.add(m)
    me.polygons.foreach_set("loop_start", np.arange(0, m * 4, 4, dtype=np.int32))
    uvl = me.uv_layers.new(name="tex")
    mats, sizes = [], []
    for li, name in enumerate(Q.names):
        img, px = texture_info(root, name)
        sizes.append(img.size[:])
        img.alpha_mode = "CHANNEL_PACKED"
        for t in sorted({Q.tint[i] for i in use if Q.tex[i] == li}):
            leaf = any(Q.flags[i] & (FLAG_LEAF | FLAG_CUT | FLAG_MOB) for i in use if Q.tex[i] == li)
            lamp = name.endswith("redstone_lamp_on")
            glass = name == B + "glass"
            mat = bpy.data.materials.new(f"{li}-{t}")
            mat["key"] = (li, t)
            mat.use_nodes = True
            nt = mat.node_tree
            nt.nodes.clear()
            out = nt.nodes.new("ShaderNodeOutputMaterial")
            tex = nt.nodes.new("ShaderNodeTexImage")
            tex.image = img
            tex.interpolation = "Closest"
            mul = nt.nodes.new("ShaderNodeMix")
            mul.data_type = "RGBA"
            mul.blend_type = "MULTIPLY"
            mul.inputs["Factor"].default_value = 1.0
            tint = [((c + 0.055) / 1.055) ** 2.4 if c > 0.04045 else c / 12.92 for c in TINTS[t]]
            nt.links.new(tex.outputs["Color"], mul.inputs[6])
            mul.inputs[7].default_value = (*tint, 1)
            dif = nt.nodes.new("ShaderNodeBsdfDiffuse")
            nt.links.new(mul.outputs[2], dif.inputs["Color"])
            surf = dif.outputs[0]
            if lamp:
                em = nt.nodes.new("ShaderNodeEmission")
                em.inputs["Strength"].default_value = 0.0
                nt.links.new(tex.outputs["Color"], em.inputs["Color"])
                mat["lamp"] = 1
                surf = em.outputs[0]
            if glass:
                tr = nt.nodes.new("ShaderNodeBsdfTransparent")
                tr.inputs["Color"].default_value = (0.86, 0.9, 0.95, 1)
                surf = tr.outputs[0]
            elif leaf:
                tr = nt.nodes.new("ShaderNodeBsdfTransparent")
                mix = nt.nodes.new("ShaderNodeMixShader")
                nt.links.new(tex.outputs["Alpha"], mix.inputs[0])
                nt.links.new(tr.outputs[0], mix.inputs[1])
                nt.links.new(surf, mix.inputs[2])
                surf = mix.outputs[0]
            nt.links.new(surf, out.inputs["Surface"])
            me.materials.append(mat)
            mats.append((li, t))
    index = {k: i for i, k in enumerate(mats)}
    me.polygons.foreach_set("material_index", np.array([index[(Q.tex[i], Q.tint[i])] for i in use], np.int32))
    uv = np.zeros((m, 4, 2), np.float32)
    for k, i in enumerate(use):
        w, h = sizes[Q.tex[i]]
        a0, b0, a1, b1 = Q.uv[i]
        hh = w if h > 2 * w else h        # an animated strip: its first frame
        s = lambda a, b: (a / w, 1.0 - b / h)
        uv[k] = (s(a0, b0), s(a0, b1), s(a1, b1), s(a1, b0))
    uvl.data.foreach_set("uv", uv.ravel())
    me.update(calc_edges=True)
    me.validate(verbose=False)
    ob = bpy.data.objects.new("world", me)
    sc.collection.objects.link(ob)
    return sc, ob, sizes, n


def cycles(sc, samples):
    import bpy
    sc.render.engine = "CYCLES"
    sc.cycles.samples = samples
    sc.cycles.max_bounces = 6
    sc.cycles.diffuse_bounces = 4
    sc.cycles.transparent_max_bounces = 48
    sc.cycles.caustics_reflective = False
    sc.cycles.caustics_refractive = False
    sc.cycles.pixel_filter_type = "BOX"
    sc.cycles.filter_width = 0.01
    sc.cycles.use_denoising = False
    sc.cycles.seed = 5
    device = arg("--device", "OPTIX")
    if device != "CPU":
        prefs = bpy.context.preferences.addons["cycles"].preferences
        prefs.compute_device_type = device
        prefs.get_devices()
        for d in prefs.devices:
            d.use = d.type == device and "Radeon" not in d.name
        sc.cycles.device = "GPU"
    sc.view_settings.view_transform = "Standard"


def add_sky(sc, strength=1.0):
    import bpy
    w = bpy.data.worlds.new("sky")
    sc.world = w
    w.use_nodes = True
    nt = w.node_tree
    nt.nodes.clear()
    out = nt.nodes.new("ShaderNodeOutputWorld")
    bg = nt.nodes.new("ShaderNodeBackground")
    geo = nt.nodes.new("ShaderNodeTexCoord")
    sep = nt.nodes.new("ShaderNodeSeparateXYZ")
    ramp = nt.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.elements[0].position = 0.47
    ramp.color_ramp.elements[0].color = (0.02, 0.02, 0.02, 1)
    ramp.color_ramp.elements[1].position = 0.56
    ramp.color_ramp.elements[1].color = (0.8, 0.8, 0.8, 1)
    e = ramp.color_ramp.elements.new(1.0)
    e.color = (1, 1, 1, 1)
    add = nt.nodes.new("ShaderNodeMath")
    add.operation = "MULTIPLY_ADD"
    add.inputs[1].default_value = 0.5
    add.inputs[2].default_value = 0.5
    nt.links.new(geo.outputs["Generated"], sep.inputs[0])
    nt.links.new(sep.outputs["Z"], add.inputs[0])
    nt.links.new(add.outputs[0], ramp.inputs[0])
    nt.links.new(ramp.outputs[0], bg.inputs["Color"])
    nt.links.new(bg.outputs[0], out.inputs["Surface"])
    bg.inputs["Strength"].default_value = strength
    return bg


def add_lamps(sc, kinds, colour):
    import bpy
    obs = []
    for (x, y, z, power, nx, ny, nz, kind) in lamps:
        if kind not in kinds:
            continue
        free = nx == ny == nz == 0
        if free:
            li = bpy.data.lights.new("lamp", "POINT")
            li.shadow_soft_size = 0.3 if kind == 2 else 0.12
            li.energy = 60.0 * power * (2.2 if kind == 2 else 1.0)
        else:
            li = bpy.data.lights.new("lamp", "AREA")
            li.shape = "RECTANGLE"
            li.size, li.size_y = 0.36, 0.24
            li.energy = 34.0 * power
        li.color = colour
        ob = bpy.data.objects.new("lamp", li)
        ob.location = to_blender([x, y, z])
        if not free:
            from mathutils import Vector
            d = np.array([nx, ny, nz]) * 1.0 + np.array([0, -0.55, 0])     # the visor throws it down
            ob.rotation_euler = Vector(to_blender(d)).to_track_quat("-Z", "Y").to_euler()
        sc.collection.objects.link(ob)
        obs.append(ob)
    return obs


def preview(path, root):
    """A quick path traced look at the layout."""
    import bpy
    sc, ob, _, _ = build_blender(root)
    cycles(sc, int(arg("--samples", "96")))
    sc.cycles.use_denoising = True
    sc.cycles.filter_width = 1.5
    sc.cycles.pixel_filter_type = "BLACKMAN_HARRIS"
    bg = add_sky(sc, 0.85)
    ramp = bg.id_data.nodes["Color Ramp"].color_ramp
    ramp.elements[1].color = (0.42, 0.46, 0.80, 1)
    ramp.elements[2].color = (0.30, 0.36, 0.72, 1)
    add_lamps(sc, (0, 1, 2), (1.0, 0.56, 0.24))
    for mat in bpy.data.materials:
        if mat.get("lamp"):
            for node in mat.node_tree.nodes:
                if node.type == "EMISSION":
                    node.inputs["Strength"].default_value = 9.0
    # The water and the paving as mirrors, only for this look.
    cam = bpy.data.cameras.new("cam")
    co = bpy.data.objects.new("cam", cam)
    from mathutils import Vector
    eye, at = np.array(PARAMS[0][:3]), np.array(PARAMS[1][:2] + [0.0])
    co.location = to_blender(eye)
    co.rotation_euler = Vector(to_blender(at - eye)).to_track_quat("-Z", "Y").to_euler()
    sc.collection.objects.link(co)
    sc.camera = co
    W, H = (int(s) for s in arg("--size", "960x540").split("x"))
    cam.sensor_fit = "VERTICAL"
    cam.angle = 2 * math.atan(PARAMS[0][3] / 2)
    sc.render.resolution_x, sc.render.resolution_y = W, H
    water = bpy.data.materials.new("water")
    water.use_nodes = True
    water.node_tree.nodes["Principled BSDF"].inputs["Base Color"].default_value = (0.01, 0.015, 0.015, 1)
    water.node_tree.nodes["Principled BSDF"].inputs["Roughness"].default_value = 0.03
    bpy.ops.mesh.primitive_plane_add(size=1, location=(-7.5, 0, POOL_Y))
    bpy.context.object.scale = (9, 22, 1)
    bpy.context.object.data.materials.append(water)
    # mist
    if arg("--mist", "1") != "0":
        vol = bpy.data.materials.new("mist")
        vol.use_nodes = True
        nt = vol.node_tree
        nt.nodes.clear()
        out = nt.nodes.new("ShaderNodeOutputMaterial")
        sca = nt.nodes.new("ShaderNodeVolumeScatter")
        sca.inputs["Density"].default_value = float(arg("--mist", "0.016"))
        sca.inputs["Color"].default_value = (0.9, 0.93, 1, 1)
        nt.links.new(sca.outputs[0], out.inputs["Volume"])
        bpy.ops.mesh.primitive_cube_add(size=1, location=(0, 14, 12))
        bpy.context.object.scale = (90, 70, 34)
        bpy.context.object.data.materials.append(vol)
        sc.cycles.volume_bounces = 1
    sc.render.filepath = path
    sc.view_settings.exposure = float(arg("--exposure", "0.8"))
    bpy.ops.render.render(write_still=True)


def bake(root, keep_order, width, pos, height):
    """The light map: for every kept quad a small tile, its outer texel centres just inside the quad's corners."""
    import bpy
    samples = int(arg("--samples", "512"))
    sc, world_ob, _, _ = build_blender(root)
    cycles(sc, samples)
    k = keep_order
    p, u, v = np.array(Q.p, float)[k], np.array(Q.u, float)[k], np.array(Q.v, float)[k]
    res = np.array(Q.res)[k]
    n = np.cross(v, u)
    n /= np.linalg.norm(n, axis=1)[:, None]
    bn = np.array(Q.bake_n, float)[k]
    has = np.linalg.norm(bn, axis=1) > 0.1
    bn = np.where(has[:, None], bn, n)
    e = 0.035                                        # how far inside the edge the outer texels sit
    lu, lv = np.linalg.norm(u, axis=1), np.linalg.norm(v, axis=1)
    eu, ev = np.minimum(e / lu, 0.25), np.minimum(e / lv, 0.25)
    # parameter t(texel centre i) = eu + (1 - 2 eu) * i / (w - 1), extended by half a texel both ways
    su, sv = (1 - 2 * eu) / (res[:, 0] - 1), (1 - 2 * ev) / (res[:, 1] - 1)
    u0, u1 = eu - su * 0.5, 1 - eu + su * 0.5
    v0, v1 = ev - sv * 0.5, 1 - ev + sv * 0.5
    tilted = has & (np.abs((bn * n).sum(1)) < 0.98)
    x0, y0 = pos[:, 0], pos[:, 1]
    x1, y1 = x0 + res[:, 0], y0 + res[:, 1]
    corners, normals, uv = [], [], []
    f = ~tilted
    # Animals move: their light is taken a little way off them, or they would wear their own shadows.
    mob = (np.array(Q.flags)[k][f] & FLAG_MOB) != 0
    q0 = p[f] + n[f] * np.where(mob, 0.14, 0.004)[:, None]
    for (cu, cv) in ((u0, v0), (u0, v1), (u1, v1), (u1, v0)):
        corners.append(q0 + u[f] * cu[f][:, None] + v[f] * cv[f][:, None])
    corners = [np.stack(corners, 1)]
    normals.append(n[f])
    # Blender's images start at the bottom: rows are flipped when read back.
    uv.append(np.stack([np.stack([cx[f] / width, cy[f] / height], -1)
                        for (cx, cy) in ((x0, y0), (x0, y1), (x1, y1), (x1, y0))], 1))
    # Plants and leaves are lit as if they faced bn: a small plate for every light map texel of theirs.
    for i in np.nonzero(tilted)[0]:
        a = np.cross(bn[i], (0.0, 0.0, 1.0) if abs(bn[i][2]) < 0.8 else (1.0, 0.0, 0.0))
        a *= 0.015 / np.linalg.norm(a)
        b = np.cross(bn[i], a)
        w, h = res[i]
        for ty in range(h):
            for tx in range(w):
                c = p[i] + u[i] * (eu[i] + (1 - 2 * eu[i]) * tx / (w - 1)) + v[i] * (ev[i] + (1 - 2 * ev[i]) * ty / (h - 1))
                c = c + bn[i] * 0.05
                corners.append(np.array([[c - a - b, c - a + b, c + a + b, c + a - b]]))
                normals.append(bn[i][None])
                tu, tv = x0[i] + tx, y0[i] + ty
                uv.append(np.array([[(tu, tv), (tu, tv + 1), (tu + 1, tv + 1), (tu + 1, tv)]], float) / (width, height))
    corners, normals, uv = np.concatenate(corners), np.concatenate(normals), np.concatenate(uv)
    # Every plate must show its front to its own normal.
    turned = (np.cross(corners[:, 1] - corners[:, 0], corners[:, 3] - corners[:, 0]) * normals).sum(1) < 0
    corners[turned] = corners[turned][:, ::-1]
    uv[turned] = uv[turned][:, ::-1]
    m = len(corners)
    me = bpy.data.meshes.new("bake")
    me.vertices.add(m * 4)
    me.vertices.foreach_set("co", to_blender(corners.reshape(-1, 3)).astype(np.float32).ravel())
    me.loops.add(m * 4)
    me.loops.foreach_set("vertex_index", np.arange(m * 4, dtype=np.int32))
    me.polygons.add(m)
    me.polygons.foreach_set("loop_start", np.arange(0, m * 4, 4, dtype=np.int32))
    uvl = me.uv_layers.new(name="light")
    uvl.data.foreach_set("uv", uv.astype(np.float32).ravel())
    me.update(calc_edges=True)
    ob = bpy.data.objects.new("bake", me)
    sc.collection.objects.link(ob)
    for attr in ("visible_diffuse", "visible_glossy", "visible_transmission", "visible_volume_scatter", "visible_shadow"):
        setattr(ob, attr, False)
    img = bpy.data.images.new("light", width, height, alpha=False, float_buffer=True)
    img.colorspace_settings.name = "Non-Color"
    mat = bpy.data.materials.new("bake")
    mat.use_nodes = True
    nt = mat.node_tree
    nt.nodes.clear()
    out = nt.nodes.new("ShaderNodeOutputMaterial")
    dif = nt.nodes.new("ShaderNodeBsdfDiffuse")
    dif.inputs["Color"].default_value = (1, 1, 1, 1)
    nt.links.new(dif.outputs[0], out.inputs["Surface"])
    node = nt.nodes.new("ShaderNodeTexImage")
    node.image = img
    nt.nodes.active = node
    me.materials.append(mat)
    for o in sc.objects:
        o.select_set(o == ob)
    bpy.context.view_layer.objects.active = ob
    sc.render.bake.margin = 0
    sc.render.bake.use_selected_to_active = False
    sc.render.bake.use_pass_direct = True
    sc.render.bake.use_pass_indirect = True
    sc.render.bake.use_pass_color = False

    def run(label):
        t = time.time()
        bpy.ops.object.bake(type="DIFFUSE", pass_filter={"DIRECT", "INDIRECT"}, margin=0)
        a = np.empty(width * height * 4, np.float32)
        img.pixels.foreach_get(a)
        a = a.reshape(height, width, 4)[..., :3].mean(-1)
        print(f"bake {label}: {time.time() - t:.1f} s, mean {a.mean():.4f}, max {a.max():.3f}", flush=True)
        return a

    channels = []
    bg = add_sky(sc, 1.0)
    channels.append(run("sky"))
    bg.inputs["Strength"].default_value = 0.0
    for kinds in ((0,), (2,), (1,)):
        obs = add_lamps(sc, kinds, (1, 1, 1))
        channels.append(run(f"lamps {kinds}"))
        for o in obs:
            bpy.data.objects.remove(o)
    return channels


def main():
    root = arg("--textures")
    out = arg("--out")
    world()
    mesh_blocks()
    flags = np.array(Q.flags)
    print(f"{len(Q.p)} quads, {len(grid)} cubes, {len(boxes)} boxes, {len(lamps)} lamps, {len(Q.names)} textures", flush=True)
    if arg("--preview"):
        preview(arg("--preview"), root)
        return
    keep = np.nonzero(visible(Q))[0]
    glass = (flags[keep] & FLAG_GLASS) != 0
    cut = (flags[keep] & FLAG_CUT) != 0
    c = np.array(Q.p, float)[keep] + np.array(Q.u, float)[keep] / 2 + np.array(Q.v, float)[keep] / 2
    dist = np.linalg.norm(c - EYE, axis=1)
    # Solid front to back, then cut-outs front to back, then glass back to front.
    kind = np.where(glass, 2, np.where(cut, 1, 0))
    order = np.lexsort((np.where(glass, -dist, dist), kind))
    keep = keep[order]
    kind = kind[order]
    res = [Q.res[i] for i in keep]
    width, pos, height = atlas(res)
    height = (height + 3) // 4 * 4
    print(f"kept {len(keep)} ({(kind == 0).sum()} solid, {(kind == 1).sum()} cut, {(kind == 2).sum()} glass), light map "
          f"{width}x{height}", flush=True)

    # the four lamps nearest to a quad (and in front of it), for its wet highlights
    L = np.array([l[:3] for l in lamps])
    LN = np.array([l[4:7] for l in lamps])
    LP = np.array([l[3] for l in lamps])
    cc = c[order]
    d2 = ((cc[:, None, :] - L[None]) ** 2).sum(-1)
    facing = ((cc[:, None, :] - L[None]) * LN[None]).sum(-1)
    behind = (np.linalg.norm(LN, axis=1) > 0)[None] & (facing < -0.3)
    score = d2 / LP[None] + behind * 1e6
    near = np.argsort(score, axis=1)[:, :4]
    near = np.where(np.take_along_axis(score, near, 1) > 400, 255, near).astype(np.uint8)

    channels = bake(root, keep, width, pos, height) if arg("--samples", "1") != "0" else [np.ones((height, width))] * 4
    scales = [float(max(np.percentile(a[a > 0], 99.9) if (a > 0).any() else 1.0, 1e-3)) for a in channels]
    # The lamps' hot spots matter: allow four times the 99.9th percentile.
    scales = [s * f for s, f in zip(scales, (1.05, 2.0, 1.5, 2.0))]
    PARAMS[5] = scales
    rgba = np.stack([np.clip(np.sqrt(np.clip(a / s, 0, 1)) * 255 + 0.5, 0, 255).astype(np.uint8)
                     for a, s in zip(channels, scales)], -1)
    size_l = pack_png(os.path.join(out, "light.png"), width, height, rgba.tobytes())

    # ---- the world file
    W, D, top = cover_map(keep)
    blob = bytearray()
    blob += b"RGS2"
    ns, nc, ng = int((kind == 0).sum()), int((kind == 1).sum()), int((kind == 2).sum())
    blob += struct.pack("<10I", ns, nc, ng, len(lamps), len(Q.names), W, D, width, height, 0)
    blob += struct.pack("<4I", COUNTS["ripples"], COUNTS["rain"], COUNTS["splashes"], COUNTS["drips"])
    for i in range(16):
        blob += struct.pack("<4f", *PARAMS[i])
    for l in lamps:
        blob += struct.pack("<8f", *l)
    for name in Q.names:
        b = name.encode()
        blob += struct.pack("<B", len(b)) + b
    blob += np.clip((top + 8.0) * 8.0, 0, 255).astype(np.uint8).tobytes()
    q16 = lambda a: np.clip(np.round(np.array(a, float)[keep] * 256.0), -32768, 32767).astype("<i2")
    P, U, V = q16(Q.p), q16(Q.u), q16(Q.v)
    rec = np.zeros((len(keep), 44), np.uint8)

    def put(at, a):
        b = np.ascontiguousarray(a).view(np.uint8).reshape(len(keep), -1)
        rec[:, at:at + b.shape[1]] = b
    put(0, P)
    put(6, np.array(Q.bone, "<i2")[keep][:, None])
    put(8, U)
    put(14, np.array(Q.sway, "<i2")[keep][:, None])
    put(16, V)
    put(22, np.array(Q.flags, "<i2")[keep][:, None])
    put(24, np.array(Q.uv, np.uint8)[keep])
    put(28, np.array(Q.tex, np.uint8)[keep][:, None])
    put(29, np.array(Q.tint, np.uint8)[keep][:, None])
    put(30, np.array(res, np.uint8))
    put(32, pos.astype("<u2"))
    put(36, near)
    put(40, np.zeros((len(keep), 4), np.uint8))
    blob += rec.T.tobytes()              # byte planes compress better
    side = 1024
    rows = -(-len(blob) // (side * 4))
    blob += bytes(rows * side * 4 - len(blob))
    size_w = pack_png(os.path.join(out, "world.png"), side, rows, bytes(blob))
    print(f"world.png {size_w} bytes, light.png {size_l} bytes, scales {scales}", flush=True)
    print("textures: " + ", ".join(Q.names), flush=True)


main()
