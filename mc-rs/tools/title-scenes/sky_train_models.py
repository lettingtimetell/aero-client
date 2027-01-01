"""The block models of the Sky Train title scene.

    python sky_train_models.py OUT_FILE.png [ATTACH_LINES.txt]

Every model is a small box of block ids (see BLOCKS; the scene's text file names their textures).
x runs along the railway, y up, z towards the train; the scene looks at the +z and the x sides.
The file is a grey PNG used as a plain byte stream (see `write`), so that the client can read it
with the decoder it already has.
"""
import math
import struct
import sys
import zlib

import numpy as np
from PIL import Image

BLOCKS = [
    "air", "quartz", "pillar", "white", "blueglass", "glass", "grass", "dirt", "stone", "leaves",
    "jungleleaves", "log", "junglelog", "sand", "lamp", "bluewool", "prismarine", "waterfall",
    "snow", "birchleaves", "birchlog", "cyanglass", "iron", "pool", "andesite", "limewool", "rail",
    "tallgrass", "orchid", "dandelion", "poppy", "darkglass", "whitewool", "redwool", "yellowwool",
    "greywool", "tealclay", "mossy", "cobble", "fern", "orangewool", "pinkwool", "blackwool",
    "sheepface", "planks", "gravel",
]
B = {name: i for i, name in enumerate(BLOCKS)}
GLASSY = [B["blueglass"], B["glass"], B["cyanglass"], B["darkglass"]]


def h2(x, y, s):
    x, y = np.asarray(x, np.int64), np.asarray(y, np.int64)
    h = (x * 374761393 + y * 668265263 + s * 1274126177) & 0xFFFFFFFF
    h = ((h ^ (h >> 13)) * 1274126177) & 0xFFFFFFFF
    h = ((h ^ (h >> 16)) * 2246822519) & 0xFFFFFFFF
    return ((h ^ (h >> 13)) & 0xFFFFFF) / 16777216.0


def noise(x, y, s):
    x, y = np.asarray(x, float), np.asarray(y, float)
    ix, iy = np.floor(x).astype(np.int64), np.floor(y).astype(np.int64)
    fx, fy = x - ix, y - iy
    fx, fy = fx * fx * (3 - 2 * fx), fy * fy * (3 - 2 * fy)
    a = h2(ix, iy, s) * (1 - fx) + h2(ix + 1, iy, s) * fx
    b = h2(ix, iy + 1, s) * (1 - fx) + h2(ix + 1, iy + 1, s) * fx
    return a * (1 - fy) + b * fy


def fbm(x, y, s, octaves=4):
    r, amp, tot = 0.0, 1.0, 0.0
    for o in range(octaves):
        r = r + amp * noise(np.asarray(x) * 2.0**o, np.asarray(y) * 2.0**o, s + o * 17)
        tot += amp
        amp *= 0.5
    return r / tot


class Model:
    """A box of blocks; `origin` is the block that sits on the spot where the model is placed."""

    def __init__(self, name, sx, sy, sz, scale=1):
        self.name, self.scale = name, scale
        self.v = np.zeros((sx, sy, sz), np.uint8)
        self.origin = (sx // 2, 0, sz // 2)
        x, y, z = np.meshgrid(np.arange(sx), np.arange(sy), np.arange(sz), indexing="ij")
        self.x, self.y, self.z = x + 0.5 - sx / 2, y + 0.5, z + 0.5 - sz / 2

    def put(self, mask, block):
        self.v[mask] = B[block]

    def set(self, x, y, z, block, only_air=False):
        sx, sy, sz = self.v.shape
        if 0 <= x < sx and 0 <= y < sy and 0 <= z < sz and not (only_air and self.v[x, y, z]):
            self.v[x, y, z] = B[block]

    def get(self, x, y, z):
        sx, sy, sz = self.v.shape
        return int(self.v[x, y, z]) if 0 <= x < sx and 0 <= y < sy and 0 <= z < sz else 0

    def crop(self):
        """Drop empty margins (keeps the origin where it is)."""
        filled = np.argwhere(self.v)
        lo, hi = filled.min(0), filled.max(0) + 1
        self.v = self.v[lo[0]:hi[0], lo[1]:hi[1], lo[2]:hi[2]]
        self.origin = tuple(int(o - l) for o, l in zip(self.origin, lo))
        return self


def shell(mask):
    """The cells of `mask` with an open side."""
    p = np.pad(mask, 1)
    inner = p[:-2, 1:-1, 1:-1] & p[2:, 1:-1, 1:-1] & p[1:-1, :-2, 1:-1] & p[1:-1, 2:, 1:-1] & p[1:-1, 1:-1, :-2] & p[1:-1, 1:-1, 2:]
    return mask & ~inner


# ---- trees and plants

def oak(m, x, y, z, rng, height=None, leaves="leaves", log="log", r=2.6):
    h = height or int(rng.integers(4, 7))
    for j in range(h):
        m.set(x, y + j, z, log)
    cy = y + h
    R = int(r) + 1
    for dx in range(-R, R + 1):
        for dz in range(-R, R + 1):
            for dy in range(-2, R):
                d = math.sqrt(dx * dx + dz * dz + (dy * 1.35) ** 2)
                if d < r - 0.35 * rng.random() - (0.5 if dy < -1 else 0):
                    m.set(x + dx, cy + dy, z + dz, leaves, only_air=True)


def big_tree(m, x, y, z, rng, height, leaves="jungleleaves", log="junglelog", r=5.0):
    """A tall tree with a broad, layered crown and a few side crowns."""
    for j in range(height):
        for dx, dz in ((0, 0), (1, 0), (0, 1), (1, 1)):
            m.set(x + dx, y + j, z + dz, log)
    blobs = [(0.5, height, 0.5, r)]
    for _ in range(int(rng.integers(3, 6))):
        a = rng.uniform(0, 2 * math.pi)
        q = rng.uniform(0.45, 0.85) * r
        dy = -rng.uniform(1.0, height * 0.35)
        blobs.append((math.cos(a) * q * 1.35, height + dy, math.sin(a) * q * 1.35, r * rng.uniform(0.5, 0.75)))
        steps = int(q * 1.3) + 1
        for s in range(steps):
            f = s / steps
            m.set(int(round(x + math.cos(a) * q * 1.3 * f)), int(round(y + height + dy - 2 + f * 2)), int(round(z + math.sin(a) * q * 1.3 * f)), log)
    for bx, by, bz, br in blobs:
        R = int(br) + 1
        for dx in range(-R, R + 1):
            for dz in range(-R, R + 1):
                for dy in range(-R, R + 1):
                    if dy < -br * 0.35:
                        continue
                    d = math.sqrt(dx * dx + dz * dz + (dy * 1.7) ** 2)
                    if d < br - 0.8 * rng.random():
                        at = (x + bx + dx, y + by + dy, z + bz + dz)
                        # Not round(): it takes halves to even numbers and leaves gaps.
                        m.set(*(math.floor(v + 0.5) for v in at), leaves, only_air=True)


def palm(m, x, y, z, rng, height=8, lean=0.18):
    a = rng.uniform(0, 2 * math.pi)
    px, pz = float(x), float(z)
    for j in range(height):
        px += math.cos(a) * lean * j / height * 2
        pz += math.sin(a) * lean * j / height * 2
        m.set(int(round(px)), y + j, int(round(pz)), "junglelog")
    cx, cy, cz = int(round(px)), y + height, int(round(pz))
    m.set(cx, cy, cz, "jungleleaves")
    for k in range(8):
        b = k * math.pi / 4 + 0.2
        n = 5 if k % 2 == 0 else 4
        for s in range(1, n + 1):
            drop = 0 if s < 3 else (1 if s < n else 2)
            m.set(int(round(cx + math.cos(b) * s)), cy + (1 if s == 1 else 0) - drop + 0, int(round(cz + math.sin(b) * s)), "jungleleaves", only_air=True)


def garden(m, mask_top, rng, plants=0.10, trees=0.01, kinds=("leaves", "birchleaves")):
    """Plants and small trees on the grass tops given by `mask_top` (x, z) -> y of the free cell."""
    for x, z in np.argwhere(mask_top >= 0):
        y = int(mask_top[x, z])
        q = rng.random()
        if q < trees:
            leaf = kinds[int(rng.integers(len(kinds)))]
            log = "birchlog" if leaf == "birchleaves" else "log"
            oak(m, x, y, z, rng, leaves=leaf, log=log, r=rng.uniform(2.1, 3.0))
        elif q < trees + plants:
            m.set(x, y, z, ("tallgrass", "tallgrass", "tallgrass", "dandelion", "poppy", "orchid", "fern")[int(rng.integers(7))], only_air=True)


def tops(m, block="grass"):
    """(x, z) -> the free cell above the highest `block`, or -1."""
    sx, sy, sz = m.v.shape
    out = np.full((sx, sz), -1, int)
    for y in range(sy - 1):
        hit = (m.v[:, y, :] == B[block]) & (m.v[:, y + 1, :] == 0)
        out[hit] = y + 1
    return out


# ---- ground

def plinth(m, r, rx=1.0, rz=1.0, h=3, green=True):
    """A round quartz quay with a grass ring, at the model's foot."""
    d = np.sqrt((m.x / rx) ** 2 + (m.z / rz) ** 2)
    m.put((d < r + 1.5) & (m.y < h - 1), "quartz")
    m.put((d < r + 2.5) & (m.y > h - 1) & (m.y < h), "quartz")
    m.put((d > r + 0.6) & (d < r + 1.6) & (m.y > h - 2) & (m.y < h - 1), "lamp")
    if green:
        m.put((d < r + 1.2) & (m.y > h - 1) & (m.y < h), "grass")
    return h


# ---- buildings

def sail(name, w, h, d, seed, lean=1.0, fin=True):
    """A glass sail: one straight edge, one swelling edge, white ribs and a white spar."""
    rng = np.random.default_rng(seed)
    m = Model(name, 2 * w + 10, h + 10, d + 18)
    base = plinth(m, max(w, d) * 0.55, rx=1.15, rz=0.8)
    t = np.clip((m.y - base) / h, 0, 1)
    right = w * 0.40 - w * 0.16 * t**2
    bulge = np.sin(np.clip(t * 0.93 + 0.07, 0, 1) * math.pi) ** 0.75
    left = right - np.maximum(w * (0.62 * (1 - t**1.7) + 0.28 * bulge * (1 - t)), 0.0)
    if lean < 0:
        left, right = -right, -left
    mid, half = (left + right) / 2, (right - left) / 2
    u = (m.x - mid) / np.maximum(half, 0.01)
    depth = d * 0.5 * (1 - 0.72 * t**1.4)
    inside = (np.abs(u) < 1) & (m.y > base) & (t < 0.985) & (np.abs(m.z) < depth * np.sqrt(np.clip(1 - u * u, 0, 1)) + 0.35)
    m.put(inside, "blueglass")
    m.put(inside & ((m.y - base).astype(int) % 9 == 8), "quartz")
    # The seam down the middle of the front follows the sail's curve.
    m.put(inside & (np.abs(m.x - (mid + half * 0.18)) < 0.55), "quartz")
    if fin:
        # The spar leaves the quay beside the swelling edge, sweeps over the tip and curls down
        # behind the straight one, like the crest of a wave.
        out = -1 if lean > 0 else 1
        foot, crest = out * w * 0.74, -out * w * 0.30
        near = np.full(m.x.shape, 99.0)
        thick = np.ones(m.x.shape)
        for k in range(260):
            q = k / 259
            if q < 0.72:
                a = q / 0.72
                px = foot + (0 - foot) * a**2.3
                py = h * 1.02 * math.sin(a * math.pi / 2) ** 0.92
            else:
                a = (q - 0.72) / 0.28
                px = crest * math.sin(a * math.pi * 0.62)
                py = h * 1.02 - w * 0.62 * (1 - math.cos(a * math.pi * 0.62))
            dist = np.hypot(m.x - px, m.y - base - py)
            closer = dist < near
            near = np.where(closer, dist, near)
            thick = np.where(closer, 1.75 - 1.15 * q, thick)
        m.put((near < thick) & (np.abs(m.z) < thick * 0.9 + 0.2) & (m.y > base - 1), "quartz")
    garden(m, tops(m), rng, plants=0.3, trees=0.035)
    return m.crop()


def twist(name, rx, rz, h, seed, turn=1.6):
    """A tower whose oval floors turn as they rise; white floor plates, gardens on some."""
    rng = np.random.default_rng(seed)
    R = int(max(rx, rz)) + 6
    m = Model(name, 2 * R, h + 12, 2 * R)
    base = plinth(m, max(rx, rz) + 1)
    t = np.clip((m.y - base) / h, 0, 1)
    a = -0.5 + turn * t
    grow = 1 - 0.32 * t**2
    X = (m.x * np.cos(a) + m.z * np.sin(a)) / (rx * grow)
    Z = (-m.x * np.sin(a) + m.z * np.cos(a)) / (rz * grow)
    d = np.sqrt(X * X + Z * Z)
    floor = (m.y - base).astype(int)
    tall = (m.y > base) & (m.y < base + h)
    m.put(tall & (d < 1), "blueglass")
    m.put(tall & (d < 1) & (floor % 5 == 4), "quartz")
    m.put(tall & (d < 1.0 + 1.3 / rz) & (floor % 5 == 4), "quartz")
    ledge = tall & (floor % 15 == 0) & (floor > 4) & (d > 0.92) & (d < 1.0 + 1.3 / rz) & (h2(m.x.astype(int), m.z.astype(int), seed) < 0.75)
    m.put(ledge & (m.v == 0), "leaves")
    m.put((m.y > base + h) & (m.y < base + h + 1) & (d < 1.0), "grass")
    m.put((np.abs(m.x) < 1) & (np.abs(m.z) < 1) & (m.y > base + h) & (m.y < base + h + 8), "pillar")
    garden(m, tops(m), rng, plants=0.3, trees=0.05)
    return m.crop()


def drum(name, r, h, seed, bands=4, glass="blueglass"):
    """A round tower: bands of glass between white balconies, trees on the roof."""
    rng = np.random.default_rng(seed)
    m = Model(name, 2 * r + 12, h + 16, 2 * r + 12)
    base = plinth(m, r + 1)
    d = np.sqrt(m.x**2 + m.z**2)
    floor = (m.y - base).astype(int)
    tall = (m.y > base) & (m.y < base + h)
    crown = m.y > base + h - 6
    rad = np.where(crown, r - 2.0, r)
    m.put(tall & (d < rad), glass)
    m.put(tall & (d < rad + 1.0) & (floor % bands == bands - 1), "quartz")
    a = np.arctan2(m.z, m.x)
    m.put(tall & (d < rad + 0.6) & (d > rad - 1.5) & (np.abs(np.sin(a * 3)) < 0.10), "quartz")
    m.put((m.y > base + h - 6) & (m.y < base + h - 5) & (d < r + 1), "grass")
    m.put((m.y > base + h) & (m.y < base + h + 1) & (d < r - 1.0), "quartz")
    m.put((m.y > base + h) & (m.y < base + h + 1) & (d < r - 1.9), "grass")
    ring = tops(m)
    garden(m, ring, rng, plants=0.35, trees=0.07)
    # Greenery hanging from some balconies.
    hang = tall & (floor % (bands * 3) == bands - 2) & (d > r) & (d < r + 1.1) & (h2(m.x.astype(int), m.z.astype(int), seed + 3) < 0.5)
    m.put(hang & (m.v == 0), "leaves")
    return m.crop()


def dome_into(m, cx, cz, r, base, rng, ribs=8, trees=5):
    x, z, y = m.x - cx, m.z - cz, m.y - base
    # More than half a ball: the widest ring is a little above the ground.
    lift = 0.22 * r
    d = np.sqrt(x * x + z * z + (y - lift) ** 2)
    foot = np.sqrt(x * x + z * z)
    m.put((foot < r + 1.6) & (y < 0) & (y > -2), "quartz")
    m.put((foot < r - 1) & (y < 0) & (y > -1), "grass")
    skin = (np.abs(d - r) < 0.62) & (y > 0)
    skin = shell((d < r + 0.5) & (y > 0)) & (d > r - 1.5)
    inner = (d < r - 1.0) & (y > 0)
    # Trees and grass inside.
    sx, _, sz = m.v.shape
    for _ in range(trees):
        a, q = rng.uniform(0, 2 * math.pi), math.sqrt(rng.random()) * (r - 5)
        tx, tz = int(cx + math.cos(a) * q + sx / 2), int(cz + math.sin(a) * q + sz / 2)
        hmax = math.sqrt(max((r - 3) ** 2 - q * q, 1))
        th = int(np.clip(hmax * rng.uniform(0.35, 0.6), 3, 12))
        if rng.random() < 0.35:
            palm(m, tx, base, tz, rng, height=max(th, 4))
        else:
            oak(m, tx, base, tz, rng, height=th, leaves="jungleleaves" if rng.random() < 0.5 else "leaves", r=min(rng.uniform(2.4, 3.8), hmax * 0.45))
    m.v[(d >= r - 1.0) & (d < r + 2) & (y > 0)] = 0
    m.put(skin, "glass")
    a = np.arctan2(z, x) + 0.35
    step = 2 * math.pi / ribs
    m.put(skin & (np.abs((a + step / 2) % step - step / 2) * foot < 0.60), "quartz")
    m.put(skin & (np.abs(y - r * 0.62) < 0.55), "quartz")
    m.put((foot < 2.2) & (y > r + lift - 1.2) & (y < r + lift + 1.0), "quartz")
    m.put((foot < r + 1.4) & (foot > r - 0.8) & (y > 0) & (y < 1), "quartz")
    return inner


def domes(name, parts, seed):
    """Glass houses: `parts` is (x, z, radius) of each dome."""
    rng = np.random.default_rng(seed)
    ex = max(abs(x) + r for x, z, r in parts) + 7
    ez = max(abs(z) + r for x, z, r in parts) + 7
    m = Model(name, int(2 * ex), int(max(r for _, _, r in parts) * 1.25 + 12), int(2 * ez))
    d = np.min([np.sqrt((m.x - x) ** 2 + (m.z - z) ** 2) - r for x, z, r in parts], axis=0)
    base = 4
    m.put((d < 4.5) & (m.y < base - 1), "quartz")
    m.put((d < 5.5) & (m.y > base - 2) & (m.y < base - 1), "quartz")
    m.put((d < 4.4) & (m.y > base - 1) & (m.y < base), "grass")
    m.put((d > 3.4) & (d < 4.4) & (m.y > base - 1) & (m.y < base), "quartz")
    for x, z, r in sorted(parts, key=lambda p: p[1]):
        dome_into(m, x, z, r, base, rng, trees=int(2 + r * r / 26))
    outside = tops(m)
    garden(m, np.where(d[:, 0, :] > 2.0, outside, -1), rng, plants=0.35, trees=0.03)
    return m.crop()


def needle(name, h, seed, disc=10):
    """A slim white mast with glass discs."""
    m = Model(name, 2 * disc + 12, h + 4, 2 * disc + 12)
    rng = np.random.default_rng(seed)
    base = plinth(m, 7)
    d = np.sqrt(m.x**2 + m.z**2)
    t = np.clip((m.y - base) / h, 0, 1)
    rad = 1.1 + 3.4 * (1 - t) ** 3
    m.put((m.y > base) & (d < rad) & (m.y < base + h - 3), "quartz")
    m.put((m.y >= base + h - 3) & (d < 0.9), "lamp")
    for at, r in ((0.62, disc), (0.80, disc * 0.6)):
        yc = base + h * at
        v = (m.y - yc) / (r * 0.34)
        lens = (np.abs(v) < 1) & (d < r * np.sqrt(np.clip(1 - v * v, 0, 1)))
        m.put(lens, "blueglass")
        m.put(lens & (np.abs(m.y - yc + 1.2) < 0.6), "quartz")
        m.put((d < r + 1.2) & (np.abs(m.y - yc + 0.2) < 0.55), "quartz")
        m.put((d < r * 0.55) & (np.abs(m.y - yc - r * 0.34) < 0.6), "quartz")
    garden(m, tops(m), rng, plants=0.3, trees=0.04)
    return m.crop()


def hoop(name, r, seed, tube=2.4):
    """A standing ring with glass on its inside: a gate over the water."""
    m = Model(name, int(2 * r + 14), int(2 * r + 6), 26)
    rng = np.random.default_rng(seed)
    base = plinth(m, r * 0.62, rx=1.3, rz=0.55)
    cy = base + r - 3
    q = np.sqrt(m.x**2 + (m.y - cy) ** 2)
    thick = tube * (1.35 - 0.55 * np.clip((m.y - base) / (2 * r), 0, 1))
    ring = np.sqrt((q - r) ** 2 + (m.z * 0.62) ** 2)
    m.put((ring < thick + 0.4) & (m.y > base - 1), "blueglass")
    m.put((ring < thick + 0.4) & (np.abs(m.z) > thick * 1.05) & (m.y > base - 1), "quartz")
    a = np.arctan2(m.y - cy, m.x)
    m.put((ring < thick + 0.7) & (np.abs(np.sin(a * 9)) < 0.09) & (m.y > base - 1), "quartz")
    m.put((q > r + thick - 0.9) & (ring < thick + 0.7) & (m.y > base - 1), "quartz")
    garden(m, tops(m), rng, plants=0.3, trees=0.05)
    return m.crop()


def terraces(name, w, d, levels, seed, step=7):
    """White oval decks stacked like leaves, each a garden; water falls from deck to deck."""
    rng = np.random.default_rng(seed)
    m = Model(name, w + 14, levels * step + 16, d + 14)
    centres = []
    for k in range(levels):
        s = 1 - 0.68 * k / max(levels - 1, 1)
        cx, cz = (k % 2 * 2 - 1) * w * 0.09 * (k > 0), -d * 0.13 * k
        rx, rz = w / 2 * s, d / 2 * s
        y0 = 2 + k * step
        centres.append((cx, cz, rx, rz, y0))
        q = np.sqrt(((m.x - cx) / rx) ** 2 + ((m.z - cz) / rz) ** 2)
        layer = (m.y > y0) & (m.y < y0 + 1)
        if k:
            m.put((q < 0.72) & (m.y > y0 - step + 1) & (m.y < y0 - 1), "blueglass")
            a = np.arctan2(m.z - cz, m.x - cx)
            m.put((q < 0.76) & (q > 0.55) & (np.abs(np.sin(a * 6)) < 0.12) & (m.y > y0 - step + 1) & (m.y < y0), "quartz")
        else:
            m.put((q < 0.93) & (m.y < y0), "quartz")
        m.put((q < 1.0) & (m.y > y0 - 1) & (m.y < y0 + 1), "quartz")
        m.put((q < 1.0 - 1.2 / rz) & layer, "grass")
        # An iron rail of glass around the deck.
        m.put((q < 1.0) & (q > 1.0 - 1.1 / rz) & (m.y > y0 + 1) & (m.y < y0 + 2) & (h2(m.x.astype(int), m.z.astype(int), 5) < 0.0), "glass")
    top = tops(m)
    garden(m, top, rng, plants=0.30, trees=0.035)
    # The falls: from the front edge of each deck down to the next one.
    sx, _, sz = m.v.shape
    for k in range(levels - 1, -1, -1):
        cx, cz, rx, rz, y0 = centres[k]
        a = rng.uniform(0.25, 0.75) * math.pi
        ex, ez = cx + math.cos(a) * rx, cz + math.sin(a) * rz
        for w0 in range(-2, 3):
            ix, iz = int(ex + sx / 2) + w0, int(ez + sz / 2) + 1
            while iz > 0 and m.get(ix, y0, iz - 1) == 0:
                iz -= 1
            for zz in range(iz - 3, iz):
                m.set(ix, y0, zz, "pool")
                for c in range(1, 8):
                    m.set(ix, y0 + c, zz, "air")
            y = y0
            while y >= 0 and m.get(ix, y, iz) == 0:
                m.set(ix, y, iz, "waterfall")
                y -= 1
    return m.crop()


def shells(name, r, seed):
    """Three white shells in a row, glass under their rims."""
    rng = np.random.default_rng(seed)
    m = Model(name, int(4.2 * r), int(1.7 * r + 8), int(2.6 * r))
    base = 3
    q = np.sqrt((m.x / (1.95 * r)) ** 2 + (m.z / (1.15 * r)) ** 2)
    m.put((q < 1) & (m.y < base), "quartz")
    m.put((q < 0.96) & (m.y > base - 1) & (m.y < base), "grass")
    for k, (cx, s) in enumerate(((-r * 0.95, 0.72), (r * 0.05, 1.0), (r * 1.05, 0.68))):
        x, y, z = (m.x - cx) / (r * s), (m.y - base) / (r * s * 1.35), m.z / (r * s * 0.8)
        d = np.sqrt(x * x + y * y + z * z)
        cut = x * 0.55 + z * 0.75 < 0.42 - 0.35 * y
        body = (d < 1) & (y > 0) & cut
        m.put(body, "blueglass")
        m.put((d < 1) & (d > 1 - 1.5 / (r * s)) & (y > 0) & cut, "quartz")
    garden(m, np.where(q[:, 0, :] < 0.95, tops(m), -1), rng, plants=0.3, trees=0.05)
    return m.crop()


def leaf_pair(name, h, seed):
    """Two slim blades leaning on each other, joined by white bridges."""
    m = Model(name, 44, h + 14, 26)
    rng = np.random.default_rng(seed)
    base = plinth(m, 12, rx=1.25, rz=0.8)
    for side, hh in ((-1, h), (1, h * 0.8)):
        t = np.clip((m.y - base) / hh, 0, 1)
        c = side * (9.5 - 5.5 * np.sin(t * math.pi * 0.5) + 2.0 * np.sin(t * math.pi))
        half = 5.2 * np.sin(np.clip(t * 0.86 + 0.14, 0, 1) * math.pi) ** 0.8
        dep = 6.5 * (1 - 0.6 * t)
        u = (m.x - c) / np.maximum(half, 0.01)
        body = (np.abs(u) < 1) & (np.abs(m.z) < dep * np.sqrt(np.clip(1 - u * u, 0, 1)) + 0.3) & (m.y > base) & (t < 0.99)
        m.put(body, "blueglass" if side < 0 else "cyanglass")
        m.put(body & ((m.y - base).astype(int) % 7 == 6), "quartz")
        m.put(body & (side * u < -0.72), "quartz")
    for f in (0.3, 0.52):
        y = base + int(h * f)
        m.put((np.abs(m.x) < 8) & (np.abs(m.z) < 1.6) & (m.y > y) & (m.y < y + 1) & (m.v == 0), "quartz")
        m.put((np.abs(m.x) < 8) & (np.abs(m.z) < 1.6) & (np.abs(m.z) > 0.9) & (m.y > y + 1) & (m.y < y + 3) & (m.v == 0), "glass")
        m.put((np.abs(m.x) < 8) & (np.abs(m.z) < 1.6) & (m.y > y + 3) & (m.y < y + 4) & (m.v == 0), "quartz")
    garden(m, tops(m), rng, plants=0.3, trees=0.05)
    return m.crop()


# ---- land

def island(name, w, d, top, seed, cliff=0.6, trees=0.02, big=2, falls=1, beach=True, palms=2):
    """An island of grass and stone with trees, a beach or cliffs, and waterfalls at its front."""
    rng = np.random.default_rng(seed)
    m = Model(name, w + 14, top + 34, d + 14)
    sx, sy, sz = m.v.shape
    X, Z = m.x[:, 0, :], m.z[:, 0, :]
    q = np.sqrt((X / (w / 2)) ** 2 + (Z / (d / 2)) ** 2)
    q = q + (fbm(X * 0.09 + 40, Z * 0.09, seed) - 0.5) * 0.55
    body = np.clip(1 - q, 0, 1)
    hills = fbm(X * 0.055, Z * 0.055 + 9, seed + 5)
    gentle = np.clip(body / 0.25, 0, 1) ** 0.6 * (top * (0.45 + 0.75 * hills))
    # Cliffs: steep walls with a broken ledge half way up, a rolling plateau on top.
    rough = fbm(X * 0.16, Z * 0.16 + 3, seed + 6)
    wall = np.clip((body + (rough - 0.5) * 0.16) / 0.10, 0, 1)
    upper = np.clip((body + (rough - 0.5) * 0.30 - 0.10) / 0.09, 0, 1)
    steep = top * (0.42 + 0.30 * rough) * wall + top * (0.22 + 0.45 * hills) * upper
    height = np.where(body > 0, cliff * steep + (1 - cliff) * gentle, 0)
    height = np.where((q < 1.06) & (height < 2), 2 if beach else 1, height)
    height = np.where(q > 1.06, 0, height).astype(int)
    for y in range(sy):
        solid = y < height
        surface = y == height - 1
        slope = np.zeros_like(height)
        for dx, dz in ((1, 0), (-1, 0), (0, 1), (0, -1)):
            slope = np.maximum(slope, height - np.roll(height, (dx, dz), (0, 1)))
        block = np.full(height.shape, B["stone"], np.uint8)
        block[noise(X * 0.3 + Z * 0.3, y * 0.45 + X * 0 + 0.5, seed + 9) < 0.30] = B["andesite"]
        block[h2(X.astype(int) * 3, Z.astype(int) + y * 5, seed + 10) < 0.05] = B["mossy"]
        block[(y > height - 3) & (slope < 7)] = B["dirt"]
        block[surface] = B["grass"]
        if beach:
            block[(height <= 3)] = B["sand"]
        m.v[:, y, :][solid] = block[solid]
    top_y = tops(m)
    # Falls from the front rim: the first column behind a cliff that looks at the train.
    for _ in range(falls):
        best = None
        for _try in range(60):
            x = int(rng.integers(sx // 5, sx * 4 // 5))
            column = height[x]
            for z in range(sz - 2, 1, -1):
                drop = column[z] - column[z + 1]
                if column[z] > top * 0.45 and drop >= 3:
                    if best is None or column[z] - column[min(z + 3, sz - 1)] > best[0]:
                        best = (column[z] - column[min(z + 3, sz - 1)], x, z)
                    break
        if best:
            _, x, z = best
            for w0 in range(-3, 4):
                y = height[min(max(x, 0), sx - 1)][z]
                for back in range(4):
                    yy = height[x + w0][z - back] - 1
                    m.set(x + w0, yy, z - back, "pool")
                    top_y[x + w0, z - back] = -1
                zz, yy = z + 1, y - 1
                while yy >= 0 and zz < sz:
                    if m.get(x + w0, yy, zz) == 0:
                        m.set(x + w0, yy, zz, "waterfall")
                        yy -= 1
                    else:
                        zz += 1
                    top_y[x + w0, min(zz, sz - 1)] = -1
    # Trees.
    spots = np.argwhere((top_y > 2) & (body > 0.08))
    if len(spots):
        for _ in range(big):
            x, z = spots[int(rng.integers(len(spots)))]
            big_tree(m, x, int(top_y[x, z]), z, rng, int(rng.integers(8, 15)), r=rng.uniform(4.2, 6.4))
    garden(m, top_y * (body > 0.05) - (body <= 0.05), rng, plants=0.22, trees=trees, kinds=("leaves", "leaves", "jungleleaves", "birchleaves"))
    shore = np.argwhere((height > 0) & (height <= 3))
    for _ in range(palms):
        if len(shore):
            x, z = shore[int(rng.integers(len(shore)))]
            palm(m, x, int(height[x, z]), z, rng, height=int(rng.integers(6, 11)))
    return m.crop()


def mountain(name, w, h, d, seed, snow=0.62, scale=4):
    """A mountain range in big blocks (it stands far away)."""
    rng = np.random.default_rng(seed)
    m = Model(name, w, h + 4, d, scale)
    X, Z = m.x[:, 0, :], m.z[:, 0, :]
    side = np.clip(1 - (np.abs(X) / (w / 2)) ** 3, 0, 1)
    front = np.clip(1 - (np.abs(Z) / (d / 2)) ** 2, 0, 1)
    ridge = 1 - np.abs(2 * fbm(X * 0.045 + 13, Z * 0.05, seed, 3) - 1)
    peaks = ridge**1.8 * 0.75 + 0.35 * fbm(X * 0.11, Z * 0.11, seed + 3, 4)
    height = (h * 1.12 * peaks * side**0.8 * front**0.8).clip(0, h).astype(int)
    sx, sy, sz = m.v.shape
    for y in range(sy):
        slope = np.zeros_like(height)
        for dx, dz in ((1, 0), (-1, 0), (0, 1), (0, -1)):
            slope = np.maximum(slope, height - np.roll(height, (dx, dz), (0, 1)))
        block = np.full(height.shape, B["stone"], np.uint8)
        block[noise(X * 0.35, y * 0.5 + Z * 0.2, seed + 9) < 0.35] = B["andesite"]
        green = (y > height - 2) & (slope < 5)
        block[green] = B["grass"]
        line = h * snow + 5 * (fbm(X * 0.2, Z * 0.2, seed + 8) - 0.5)
        block[(y > height - 6) & (y > line)] = B["snow"]
        solid = y < height
        m.v[:, y, :][solid] = block[solid]
    # Woods on the lower slopes: single leaf blocks are whole trees from here.
    top_y = tops(m)
    for x, z in np.argwhere(top_y > 0):
        y = int(top_y[x, z])
        if y < h * 0.40 and noise(x * 0.3, z * 0.3, seed + 4) > 0.42:
            m.set(x, y, z, "leaves" if noise(x * 0.5, z * 0.5, seed + 6) < 0.6 else "jungleleaves")
    return m.crop()


# ---- the railway

def deck(name, seed, n=4):
    """`n` blocks of the double line's white deck: rails on gravel, a strip of meadow beside them."""
    rng = np.random.default_rng(seed)
    m = Model(name, n, 6, 7)
    m.origin = (0, 4, 3)
    m.put((m.y > 3) & (m.y < 4), "quartz")
    m.put((m.y > 2) & (m.y < 3) & (np.abs(m.z) < 2.6), "quartz")
    m.put((m.y > 1) & (m.y < 2) & (np.abs(m.z) < 1.6), "quartz")
    m.v[:, 3, 6] = B["bluewool"]
    m.v[:, 3, 3:6] = B["gravel"]
    m.v[:, 3, 1:3] = B["grass"]
    m.v[:, 4, 4] = B["rail"]
    m.v[:, 4, 0] = B["white"]
    for x in range(n):
        for z in (1, 2):
            if rng.random() < 0.62:
                m.v[x, 4, z] = B[("tallgrass", "tallgrass", "tallgrass", "fern", "dandelion", "poppy", "orchid")[int(rng.integers(7))]]
    if seed % 5 == 0:
        m.v[1:3, 4, 1] = B["leaves"]
    return m


def pier(name, h, wide=3):
    """A pillar with two arms under the deck, down into the water."""
    m = Model(name, 9, h, 7)
    # Its top meets the underside of the deck. Inside it, two faces would share a plane and flicker.
    m.origin = (4, h + 3, 3)
    m.put((np.abs(m.x) < 1.6) & (np.abs(m.z) < 1.6), "quartz")
    y = m.y - h
    arm = np.abs(np.abs(m.x) - (y + 5.0)) < 0.9
    m.put(arm & (np.abs(m.z) < 1.1) & (y > -5), "quartz")
    m.put((np.abs(m.x) < 2.6) & (np.abs(m.z) < 2.6) & (m.y < 4), "bluewool")
    return m


def mast(name):
    """A white arm with a lamp over the near line: it throws the passing shadows."""
    m = Model(name, 1, 12, 6)
    m.origin = (0, 0, 2)
    m.v[0, 0:9, 0] = B["pillar"]
    m.v[0, 9, 0:3] = B["quartz"]
    m.v[0, 10, 2:5] = B["quartz"]
    m.v[0, 9, 4] = B["lamp"]
    return m


def car(name, n=13, nose=0, window="cyanglass"):
    """A railway car, white with a light blue stripe and a band of windows."""
    m = Model(name, n, 5, 3)
    m.origin = (0, 0, 1)
    m.v[:, 0, :] = B["greywool"]
    m.v[:, 1, :] = B["white"]
    m.v[:, 2, :] = B[window]
    m.v[:, 3, :] = B["white"]
    m.v[:, 1, 2] = B["bluewool"]
    m.v[::4, 2, :] = B["white"]
    m.v[1:-1, 4, 1] = B["quartz"]
    m.v[n // 2, 1:4, 2] = B["white"]
    if nose:
        e = n - 1 if nose > 0 else 0
        s = -1 if nose > 0 else 1
        m.v[e, 3:, :] = 0
        m.v[e, 2, :] = B["white"]
        m.v[e + s, 3, :] = B[window]
        m.v[e + s, 4, :] = 0
        m.v[e + 2 * s, 2, :] = B[window]
        m.v[e, 1, 0], m.v[e, 1, 2] = B["lamp"], B["lamp"]
    return m


def cart(name):
    m = Model(name, 1, 1, 1)
    m.v[0, 0, 0] = B["iron"]
    return m


def turbine(name, h):
    m = Model(name, 7, h + 2, 7)
    base = 2
    d = np.sqrt(m.x**2 + m.z**2)
    m.put((d < 3.4) & (m.y < base), "quartz")
    m.put((d < 1.6 - 0.7 * m.y / h) & (m.y < h), "quartz")
    m.v[3, h - 1:h + 1, 2:6] = B["quartz"]
    return m


def rotor(name, r):
    """Three blades of blocks around the hub (the scene turns it)."""
    n = 2 * r + 3
    m = Model(name, n, n, 1)
    m.origin = (n // 2, n // 2, 0)
    y = m.y - n / 2
    for k in range(3):
        a = k * 2 * math.pi / 3 + math.pi / 2
        along = m.x * math.cos(a) + y * math.sin(a)
        across = -m.x * math.sin(a) + y * math.cos(a)
        m.put((along > 0) & (along < r) & (across > -0.55) & (across < 0.55 + 0.75 * np.clip(1 - np.abs(along / r - 0.35) * 1.8, 0, 1)), "white")
    m.put(np.sqrt(m.x**2 + y**2) < 1.0, "quartz")
    return m


def balloon(name, stripe, seed):
    """A hot air balloon of wool."""
    m = Model(name, 17, 24, 17)
    d = np.sqrt(m.x**2 + m.z**2)
    y = m.y - 14.5
    rad = np.where(y > 0, 8.0 * np.sqrt(np.clip(1 - (y / 8.5) ** 2, 0, 1)), 8.0 * np.clip(1 - (np.maximum(-y, 0) / 10.5) ** 1.7, 0, 1) ** 0.75)
    body = (d < rad) & (m.y > 6)
    a = np.arctan2(m.z, m.x)
    m.put(body, "whitewool")
    m.put(body & (np.sin(a * 4 + 0.4) > 0), stripe)
    m.v[7:10, 1:3, 7:10] = B["log"]
    m.v[8, 2, 8] = 0
    for x in (7, 9):
        for z in (7, 9):
            m.v[x, 3:7, z] = B["log"]
    return m.crop()


def sheep(name, wool="whitewool"):
    """A sheep, eight cells to a block."""
    m = Model(name, 15, 11, 8, -8)
    m.v[1:12, 4:10, 0:8] = B[wool]
    m.v[11:15, 7:11, 2:6] = B["sheepface"]
    m.v[11:13, 7:11, 1:7] = B[wool]
    m.v[14, 9, 2], m.v[14, 9, 5] = B["blackwool"], B["blackwool"]
    for x in (2, 9):
        for z in (0, 5):
            m.v[x:x + 3, 0:2, z:z + 3] = B["sheepface"]
            m.v[x:x + 3, 2:5, z:z + 3] = B[wool]
    return m


def parrot(name, body, wing):
    """A bright bird, eight cells to a block."""
    m = Model(name, 9, 8, 4, -8)
    m.v[3:6, 1:5, 0:4] = B[body]
    m.v[4:7, 4:8, 0:4] = B[body]
    m.v[7, 5, 1:3] = B["blackwool"]
    m.v[1:5, 2:4, 3] = B[wing]
    m.v[0:3, 0:2, 1:3] = B[wing]
    m.v[6, 6, 3] = B["blackwool"]
    m.v[4, 0, 1:3] = B["greywool"]
    return m


def gull(name, up):
    """A white bird on the wing, four cells to a block."""
    m = Model(name, 9, 10, 17, -4)
    m.v[1:8, 4, 8] = B["whitewool"]
    m.v[2:6, 4, 7:10] = B["whitewool"]
    m.v[8, 4, 8] = B["yellowwool"]
    for k in range(1, 8):
        y = 4 + (k * up) // 7
        for z in (8 - k, 8 + k):
            m.v[3 - k // 4:6 - k // 3, y, z] = B["greywool" if k > 5 else "whitewool"]
    return m


def boat(name, hull, sails):
    """A sailing boat, two cells to a block."""
    m = Model(name, 25, 34, 9, -2)
    long = np.abs(m.x + 0.5) / 12.0
    wide = 3.9 * np.sqrt(np.clip(1 - long**2.4, 0, 1))
    m.put((np.abs(m.z) < wide) & (m.y < 4), "white")
    m.put((np.abs(m.z) < wide) & (m.y > 2) & (m.y < 3), hull)
    m.put((np.abs(m.z) < wide - 1) & (m.y > 3) & (m.y < 4), "planks")
    m.v[13, 4:33, 4] = B["quartz"]
    t = (m.y - 6) / 26
    m.put((t > 0) & (t < 1) & (m.x < 0.5) & (m.x > 0.5 - 11 * (1 - t) ** 0.8) & (np.abs(m.z - 0.3) < 0.5), sails)
    m.put((t > 0) & (t < 0.8) & (m.x > 1.5) & (m.x < 1.5 + 9.5 * (1 - t / 0.8)) & (np.abs(m.z - 0.3) < 0.5), "whitewool")
    return m


def all_models():
    return [
        sheep("sheep"),
        sheep("sheep_pink", "pinkwool"),
        parrot("parrot_red", "redwool", "bluewool"),
        parrot("parrot_blue", "tealclay", "yellowwool"),
        gull("gull_up", 5),
        gull("gull_level", 1),
        gull("gull_down", -3),
        boat("boat_a", "bluewool", "whitewool"),
        boat("boat_b", "redwool", "orangewool"),
        sail("sail_a", 24, 58, 15, 1),
        sail("sail_b", 20, 46, 13, 2, lean=-1.0),
        twist("twist", 8.5, 5.5, 60, 3),
        drum("drum_a", 7, 44, 4),
        drum("drum_b", 6, 32, 5, bands=5, glass="cyanglass"),
        domes("dome_a", [(0, 0, 14)], 6),
        domes("dome_big", [(0, 0, 23), (29, 5, 9)], 5),
        domes("dome_b", [(-9, 0, 12), (9.5, 4, 8)], 7),
        domes("dome_c", [(-14, 3, 7), (0, -2, 11), (14, 5, 6)], 8),
        needle("needle", 74, 9),
        hoop("hoop", 22, 10),
        terraces("terraces_a", 42, 30, 4, 11),
        terraces("terraces_b", 34, 26, 3, 12, step=8),
        shells("shells", 13, 13),
        leaf_pair("leaf_pair", 54, 14),
        island("cliff_a", 44, 30, 24, 21, cliff=0.9, trees=0.034, big=5, falls=3, beach=False, palms=0),
        island("cliff_b", 34, 26, 19, 22, cliff=0.9, trees=0.040, big=4, falls=2, beach=False, palms=0),
        island("isle_a", 52, 34, 11, 23, cliff=0.5, trees=0.030, big=2, falls=0, palms=6),
        island("isle_b", 38, 28, 8, 24, cliff=0.4, trees=0.025, big=1, falls=0, palms=5),
        island("isle_c", 60, 36, 16, 25, cliff=0.7, trees=0.036, big=4, falls=2, palms=4),
        mountain("range_a", 110, 44, 34, 31),
        mountain("range_b", 96, 36, 34, 32, snow=0.75),
        mountain("range_c", 120, 52, 36, 33, snow=0.55),
        *(deck(f"deck_{k}", k) for k in range(1, 7)),
        pier("pier", 23),
        pier("pier_far", 21),
        mast("mast"),
        car("car", 13),
        car("car_front", 13, nose=1),
        car("car_back", 13, nose=-1),
        turbine("turbine", 34),
        rotor("rotor", 13),
        balloon("balloon_a", "orangewool", 1),
        balloon("balloon_b", "bluewool", 2),
    ]


def write(path, models):
    """Bytes: `SKYM`, then for each model a length-prefixed name, the scale, the size (3 x u8),
    the origin (3 x i16) and its cells (x fastest, then z, then y). A name of length 0 ends it."""
    # A scale below zero counts cells per block.
    out = bytearray(b"SKYM")
    for m in models:
        sx, sy, sz = m.v.shape
        assert max(sx, sy, sz) < 256, m.name
        name = m.name.encode()
        out += bytes([len(name)]) + name + bytes([m.scale & 255, sx, sy, sz]) + struct.pack("<3h", *m.origin)
        out += np.transpose(m.v, (1, 2, 0)).tobytes()
    out += b"\0"
    side = 2048
    out += bytes(-len(out) % side)
    Image.fromarray(np.frombuffer(bytes(out), np.uint8).reshape(-1, side)).save(path, optimize=True)


def grazing(models):
    """Lines for the scene's text: sheep and birds on the grass and the trees that look at us."""
    rng = np.random.default_rng(77)
    lines = []
    for m in models:
        if not m.name.startswith(("cliff", "isle", "terraces", "drum")):
            continue
        sx, sy, sz = m.v.shape
        found = {"grass": [], "leaves": []}
        for block in found:
            top = tops(m, block)
            for x, z in np.argwhere(top > 3):
                y = int(top[x, z])
                front = m.v[max(x - 1, 0):x + 3, y:y + 3, z:]
                if y + 3 < sy and not (front > 0).any():
                    found[block].append((x, y, z))
        for block, kinds, most in (("grass", ("sheep", "sheep", "sheep_pink"), 4), ("leaves", ("parrot_red", "parrot_blue"), 2)):
            spots = found[block]
            taken = []
            for _ in range(60):
                if not spots or len(taken) >= most:
                    break
                p = spots[int(rng.integers(len(spots)))]
                if all(abs(p[0] - q[0]) + abs(p[2] - q[2]) > 4 for q in taken):
                    taken.append(p)
                    at = [p[k] - m.origin[k] for k in range(3)]
                    kind = kinds[int(rng.integers(len(kinds)))]
                    lines.append(f"attach {m.name} {kind} {at[0]} {at[1]} {at[2] + 0.5:g} 0")
    return lines


if __name__ == "__main__":
    models = all_models()
    write(sys.argv[1], models)
    if len(sys.argv) > 2:
        with open(sys.argv[2], "w", newline="\n") as f:
            f.write("\n".join(grazing(models)) + "\n")
    for m in models:
        print(f"{m.name:12} {m.v.shape} origin {m.origin} blocks {int((m.v > 0).sum())} zip {len(zlib.compress(m.v.tobytes(), 9))}")
