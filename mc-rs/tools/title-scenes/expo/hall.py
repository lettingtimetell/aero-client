"""The layout: a barrel-vaulted hall, booths, a round counter, rows of block computers."""
import numpy as np

from blocks import (BLEND, BLOCK, CUTOUT, EMIT, FLOOR, GLASS, LINE, SCREEN, SOLID, WINDOW, Def, Hall,
                    spin)

W, SPRING, RISE = 22, 7, 15       # half width, height of the wall, height of the vault above it
Z0, Z1 = -92, 10                  # the end wall and the wall behind the viewer
RIB = 8                           # blocks from rib to rib


def depth(x, y):
    """How far a cell's centre is inside the vault (negative: outside)."""
    if y < SPRING:
        return W - abs(x)
    ex, ey = x / W, (y - SPRING) / RISE
    rho = np.hypot(ex, ey)
    grad = np.hypot(ex / W, ey / RISE) / max(rho, 1e-6)
    return (1 - rho) / max(grad, 1e-6)


def definitions(h, L):
    d = h.define
    # the hall
    d("tile", Def(L("coal_block"), mat=FLOOR, a=0))
    d("tile2", Def(L("hardened_clay_stained_black"), mat=FLOOR, a=1))
    d("checker", Def(L("coal_block"), mat=FLOOR, a=3))
    d("inlay", Def(L("stone_andesite_smooth"), mat=FLOOR, a=2))
    d("roof", Def(L("planks_big_oak")))
    d("wall", Def(L("hardened_clay_stained_gray")))
    d("brick", Def(L("stonebrick")))
    d("steel", Def(L("hardened_clay_stained_cyan"), b=2))
    d("sky", Def(L("glass"), mat=WINDOW, emit=(0, 0, 0, 0.05)))
    d("dark", Def(L("hardened_clay_stained_black")))
    # the booths
    d("quartz", Def(L("quartz_block_side"), L("quartz_block_top"), L("quartz_block_bottom")
                    if "textures/blocks/quartz_block_bottom.png" in L.paths else L("quartz_block_top")))
    d("lantern", Def(L("sea_lantern"), mat=EMIT, a=42, b=1, emit=(0.5, 0.85, 0.9)))
    d("panel", Def(L("sea_lantern"), mat=EMIT, a=26, b=3, emit=(0.10, 0.32, 0.62)))
    d("glow", Def(L("glowstone"), mat=EMIT, a=120, b=0, emit=(2.6, 1.7, 0.75)))
    d("books", Def(L("bookshelf"), L("planks_oak")))
    d("red", Def(L("hardened_clay_stained_red")))
    d("silver", Def(L("hardened_clay_stained_silver")))
    d("cyan", Def(L("hardened_clay_stained_cyan")))
    d("wool_blue", Def(L("wool_colored_blue")))
    d("wool_red", Def(L("wool_colored_red")))
    d("wool_gray", Def(L("wool_colored_gray")))
    d("spruce", Def(L("planks_spruce")))
    d("leaves", Def(L("leaves_oak"), b=1, cull=False))


def shell(h, L):
    """Floor, walls, vault, ribs, galleries, the window at the end."""
    h.fill("tile", (-W, -1, Z0), (W, 0, Z1))
    for x in range(-W, W):
        for z in range(Z0, Z1):
            if x % 6 == 0 or z % 6 == 0:
                h.put("tile2", x, -1, z)
    h.fill("wall", (-W - 1, 0, Z0), (-W, SPRING, Z1))
    h.fill("wall", (W, 0, Z0), (W + 1, SPRING, Z1))
    for x in range(-W - 1, W + 1):
        for y in range(SPRING, SPRING + RISE + 2):
            c = depth(x + 0.5, y + 0.5)
            if -1.9 < c <= 0:
                glass = abs(x + 0.5) < 5 or 9 < abs(x + 0.5) < 12
                h.fill("sky" if glass else "roof", (x, y, Z0), (x + 1, y + 1, Z1))
    # purlins: beams along the hall
    for x in range(-W, W):
        for y in range(SPRING, SPRING + RISE + 1):
            c = depth(x + 0.5, y + 0.5)
            if 0 < c <= 1.0 and (x in (-5, 4, -9, 8, -13, 12, -1, 0) or (y in (9, 13) and abs(x) > 14)):
                h.fill("steel", (x, y, Z0), (x + 1, y + 1, Z1))
    # ribs: two chords and a lattice between them
    bars = L("iron_bars")
    for z in range(-4, Z0, -RIB):
        for x in range(-W, W):
            for y in range(0, SPRING + RISE + 1):
                c = depth(x + 0.5, y + 0.5)
                if y < SPRING:
                    if c <= 1:
                        h.put("steel", x, y, z)
                    continue
                if 0 < c <= 0.9 or 2.3 < c <= 3.3:
                    h.put("steel", x, y, z)
                elif 0.9 < c <= 2.3 and h.get(x, y, z) == 0:
                    m = z + 0.5
                    h.quad([(x, y, m), (x + 1, y, m), (x + 1, y + 1, m), (x, y + 1, m)],
                           [(0, 1), (1, 1), (1, 0), (0, 0)], (0, 0, 1), bars, kind=CUTOUT)
    # galleries along both sides on columns
    for side in (-1, 1):
        a, b = (-W, -17) if side < 0 else (17, W)
        for z in range(Z0, Z1):
            h.fill("spruce", (a, 6, z), (b, 7, z + 1))
        edge = -17 if side < 0 else 17
        for z in range(Z0, Z1):
            rail = edge + (-0.5 if side < 0 else 0.5)
            h.quad([(rail, 7, z + 1), (rail, 7, z), (rail, 8, z), (rail, 8, z + 1)],
                   [(0, 1), (1, 1), (1, 0), (0, 0)], (-side, 0, 0), bars, kind=CUTOUT)
        column = -18 if side < 0 else 17
        for z in range(-4, Z0, -RIB):
            h.fill("steel", (column, 0, z), (column + 1, 6, z + 1))
            # brackets
            h.put("steel", column - side, 5, z)
    # the end wall and its fan window
    h.fill("brick", (-W, 0, Z0 - 1), (W, SPRING + RISE + 1, Z0))
    for x in range(-W + 1, W - 1):
        for y in range(SPRING + 1, SPRING + RISE):
            c = depth(x + 0.5, y + 0.5)
            if c < 1.5:
                continue
            frame = x in (-13, -7, -1, 0, 6, 12) or y in (11, 16)
            h.put("steel" if frame else "sky", x, y, Z0 - 1)
    # doors under it, a lamp on each side
    for x in range(-5, 3):
        for y in range(0, 6):
            h.put("steel" if x in (-5, 2) or y == 5 else "dark", x, y, Z0 - 1)
    for x in (-7, 4):
        h.put("glow", x, 4, Z0 - 1)


def lamps(h, L, behind_logo, sails):
    """Rows of small lamps hanging from the ribs, and one in every bay under the galleries."""
    rod = L("iron_bars")
    rng = np.random.default_rng(5)
    core = (4, 4, 12, 12)
    for i, z in enumerate(range(-4, Z0, -RIB // 2)):
        for x in (-15, -9, -3, 3, 9, 15):
            if z < -30 and i % 2 and abs(x) == 3:
                continue
            top = int(max(y for y in range(SPRING, SPRING + RISE) if depth(x, y + 0.5) > 3.3)) + 1
            y = 12.5 if abs(x) > 12 else 15.0 if abs(x) > 6 else 16.0
            off = sails - (x, 0, z + 0.5)
            off[:, 1] -= np.clip(sails[:, 1], y, top)
            if np.linalg.norm(off, axis=1).min() < 0.9:
                continue  # a sail hangs where this lamp would
            on = rng.random() < 0.82
            loose = on and (i * 5 + x) % 11 == 4  # a bad contact: this one blinks now and then
            m = z + 0.5
            on = on and not behind_logo((x, y + 0.25, m))
            loose = loose and on
            h.box((x - 0.25, y, m - 0.25), (x + 0.25, y + 0.5, m + 0.25),
                  L("redstone_lamp_on" if on else "redstone_lamp_off"), uv=core, occlude=False,
                  mat=EMIT if on else BLOCK, a=130, b=4 if loose else 0, bake=not on)
            h.quad([(x - 0.25, y + 0.5, m), (x + 0.25, y + 0.5, m), (x + 0.25, top, m), (x - 0.25, top, m)],
                   [(0.25, top - y), (0.75, top - y), (0.75, 0), (0.25, 0)], (0, 0, 1), rod, kind=CUTOUT)
            if on:
                h.lamps.append(((x, y + 0.2, m), (4.6, 2.9, 1.3), 0.3, 0.6))
        for x in (-20, 20):
            if i % 2:
                h.box((x - 0.25, 5.5, m - 0.25), (x + 0.25, 6, m + 0.25), L("redstone_lamp_on"), uv=core,
                      occlude=False, mat=EMIT, a=110, bake=False)
                h.lamps.append(((x, 5.4, m), (3.4, 2.1, 0.9), 0.3, 0.6))
    # cold work lights high in every bay: they draw the arches
    for z in range(0, Z0, -RIB):
        for x in (-11, 11):
            h.lamps.append(((x, 15.5, z + 0.5), (2.2, 5.0, 11.0), 0.4, 0.6))


def platform(h, x0, z0, x1, z1, top="wool_blue", edge="quartz"):
    """A booth's floor: half a block high, a pale edge and a carpet."""
    L = h.L
    for x in range(x0, x1):
        for z in range(z0, z1):
            rim = x in (x0, x1 - 1) or z in (z0, z1 - 1)
            d = h.defs[h.names[edge if rim else top]]
            faces = [f for f, (dx, dz) in ((0, (1, 0)), (1, (-1, 0)), (4, (0, 1)), (5, (0, -1)))
                     if not (x0 <= x + dx < x1 and z0 <= z + dz < z1)]
            h.box((x, 0, z), (x + 1, 0.5, z + 1), d.faces, faces=[2, *faces], occlude=False)
    h.boxes.append((x0, 0, z0, x1, 0.5, z1))


def computer(h, x, y, z, program, facing=4, case="sandstone_top", on=True):
    """A beige block with a lit screen, a keyboard before it."""
    L = h.L
    c = (x + 0.5, y + 0.5, z + 0.5)
    turn = {4: 0, 0: np.pi / 2, 5: np.pi, 1: -np.pi / 2}[facing]
    rot = spin((0, 1, 0), turn, c)
    def box(a, b, layers, **k):
        # in sixteenths of a block round the cell's centre, then turned to where it faces
        a = np.array(a) / 16 + (x, y, z)
        b = np.array(b) / 16 + (x, y, z)
        p, q = rot(a), rot(b)
        lo, hi = np.minimum(p, q), np.maximum(p, q)
        h.box(lo, hi, layers, **k)
    side = L(case)
    box((1, 0, 1), (15, 2, 14), L("stone_slab_top"))
    box((1, 2, 0), (15, 15, 13), side)
    # the screen, a hair before the case
    f = facing
    lo, hi = np.array((2.5, 4, 13.0)) / 16 + (x, y, z), np.array((13.5, 13, 13.15)) / 16 + (x, y, z)
    p, q = rot(lo), rot(hi)
    lo, hi = np.minimum(p, q), np.maximum(p, q)
    h.box(lo, hi, L("wool_colored_black"), uv=(0, 0, 16, 16), faces=[f], occlude=False,
          mat=SCREEN if on else BLOCK, a=program, b=(x * 7 + z * 13) % 256)
    if on:
        out = rot((x + 0.5, y + 0.55, z + 1.2))
        h.lamps.append((tuple(out), (0.5, 0.85, 1.1), 0.25, 0.3))


def desk(h, x0, z0, x1, z1, y=0.5):
    """A table top on a panel."""
    L = h.L
    top = L("quartz_block_top")
    h.box((x0, y + 0.8, z0), (x1, y + 1.0, z1), top)
    for x in range(x0, x1):
        h.box((x, y, z0 + 0.25), (x + 1, y + 0.8, z0 + 0.5), L("hardened_clay_stained_cyan"),
              faces=[4, 5] + ([1] if x == x0 else []) + ([0] if x == x1 - 1 else []))


def round_counter(h, cx, cz, r, y=0.5):
    """A ring of quartz with a line of light under its rim and a lit tower in its middle."""
    L = h.L
    ring = []
    for x in range(int(cx - r - 1), int(cx + r + 2)):
        for z in range(int(cz - r - 1), int(cz + r + 2)):
            d = np.hypot(x + 0.5 - cx, z + 0.5 - cz)
            if r - 1.25 < d <= r:
                ring.append((x, z))
    cells = set(ring)
    side, top = L("quartz_block_lines"), L("quartz_block_top")
    for x, z in ring:
        out = [f for f, (dx, dz) in ((0, (1, 0)), (1, (-1, 0)), (4, (0, 1)), (5, (0, -1)))
               if (x + dx, z + dz) not in cells]
        # foot, line of light, front, rim
        h.box((x, y, z), (x + 1, y + 0.75, z + 1), side, faces=out)
        h.box((x, y + 0.75, z), (x + 1, y + 1.0, z + 1), L("sea_lantern"), faces=out, mat=EMIT, a=60, b=1)
        rim = [x - 0.0, z - 0.0, x + 1.0, z + 1.0]
        for f in out:
            if f == 0:
                rim[2] += 0.25
            if f == 1:
                rim[0] -= 0.25
            if f == 4:
                rim[3] += 0.25
            if f == 5:
                rim[1] -= 0.25
        h.box((rim[0], y + 1.0, rim[1]), (rim[2], y + 1.25, rim[3]), top, faces=[2, 3, *out])
        for f in out:
            n = {0: (1, 0), 1: (-1, 0), 4: (0, 1), 5: (0, -1)}[f]
            h.lamps.append(((x + 0.5 + n[0] * 0.62, y + 0.86, z + 0.5 + n[1] * 0.62), (0.32, 0.55, 0.6), 0.12, 0.2))


def ropes(h, posts):
    """Fence posts with gilded heads and a rope that sags from one to the next."""
    from sails import line
    L = h.L
    for x, z in posts:
        h.box((x - 0.125, 0, z - 0.125), (x + 0.125, 1, z + 0.125), L("planks_big_oak"))
        h.box((x - 0.19, 1, z - 0.19), (x + 0.19, 1.19, z + 0.19), L("gold_block"))
    for (x0, z0), (x1, z1) in zip(posts[:-1], posts[1:]):
        last = None
        for i in range(9):
            t = i / 8
            p = np.array((x0 + (x1 - x0) * t, 0.86 - 0.30 * 4 * t * (1 - t), z0 + (z1 - z0) * t))
            if last is not None:
                line(h, last, p, 0.035, 2)
            last = p


def carpet(h, x0, z0, x1, z1, layer):
    for x in range(x0, x1):
        for z in range(z0, z1):
            faces = [2] + ([0] if x == x1 - 1 else []) + ([1] if x == x0 else []) + ([4] if z == z1 - 1 else [])
            h.box((x, 0, z), (x + 1, 1 / 16, z + 1), layer, faces=faces, occlude=False)


def model_box(h, layers_of, origin, size, tex, offset, rot, scale=1 / 16, **k):
    """A box of an entity model (vanilla's unfolded texture layout), its position in the model's
    own space (y down, 16 to a block) and `rot` from there to the world."""
    (x, y, z), (w, hh, d), (u, v) = origin, size, offset
    a = np.array((x, y, z), float)
    b = a + (w, hh, d)
    rect = {  # in the model's space: +x is the model's left
        "right": (u, v + d, d, hh), "front": (u + d, v + d, w, hh), "left": (u + d + w, v + d, d, hh),
        "back": (u + 2 * d + w, v + d, w, hh), "top": (u + d, v, w, d), "bottom": (u + d + w, v, w, d)}
    corners = {  # top left, bottom left, bottom right, top right as the texture shows them
        "front": [(a[0], a[1], a[2]), (a[0], b[1], a[2]), (b[0], b[1], a[2]), (b[0], a[1], a[2])],
        "back": [(b[0], a[1], b[2]), (b[0], b[1], b[2]), (a[0], b[1], b[2]), (a[0], a[1], b[2])],
        "right": [(a[0], a[1], b[2]), (a[0], b[1], b[2]), (a[0], b[1], a[2]), (a[0], a[1], a[2])],
        "left": [(b[0], a[1], a[2]), (b[0], b[1], a[2]), (b[0], b[1], b[2]), (b[0], a[1], b[2])],
        "top": [(a[0], a[1], b[2]), (a[0], a[1], a[2]), (b[0], a[1], a[2]), (b[0], a[1], b[2])],
        "bottom": [(a[0], b[1], a[2]), (a[0], b[1], b[2]), (b[0], b[1], b[2]), (b[0], b[1], a[2])]}
    normals = {"front": (0, 0, -1), "back": (0, 0, 1), "right": (-1, 0, 0), "left": (1, 0, 0),
               "top": (0, -1, 0), "bottom": (0, 1, 0)}
    for name, (tu, tv, tw, th) in rect.items():
        if tw <= 0 or th <= 0:
            continue
        # wide faces are cut into pieces of a layer's size
        tl, bl, br, tr = [np.array(c, float) for c in corners[name]]
        for px in range(0, tw, 16):
            for py in range(0, th, 16):
                pw, ph = min(16, tw - px), min(16, th - py)
                f0, f1, g0, g1 = px / tw, (px + pw) / tw, py / th, (py + ph) / th
                at = lambda s, t: rot((tl + (tr - tl) * s + (bl - tl) * t) * 1.0)
                q = [at(f0, g1), at(f1, g1), at(f1, g0), at(f0, g0)]
                n = np.cross(q[1] - q[0], q[3] - q[0])
                want = rot(np.array(normals[name], float)) - rot(np.zeros(3))
                if np.dot(n, want) < 0:
                    q = [q[1], q[0], q[3], q[2]]
                    uv = [(pw / 16, ph / 16), (0, ph / 16), (0, 0), (pw / 16, 0)]
                else:
                    uv = [(0, ph / 16), (pw / 16, ph / 16), (pw / 16, 0), (0, 0)]
                want = want / np.linalg.norm(want)
                h.quad(q, uv, want, layers_of(tex, (tu + px, tv + py, pw, ph)), **k)


def build(L, behind_logo, sails):
    """`behind_logo(p)`: whether a lamp at p has to stay off; `sails`: points on the sails."""
    h = Hall((-24, -1, Z0 - 2), (24, 26, Z1 + 2))
    h.L = L
    definitions(h, L)
    shell(h, L)
    lamps(h, L, behind_logo, sails)
    hero_booth(h, L)
    booths(h, L)
    banners(h, L)
    bat(h)
    return h


def hero_booth(h, L):
    """The lit booth right of the middle: a round counter, block computers, a wall of light."""
    for x in range(0, 22):
        for z in range(-27, -8):
            rim = x == 0 or z == -9
            h.put("inlay" if rim else "checker", x, -1, z)
    cx, cz = 5.5, -14.5
    round_counter(h, cx, cz, 3.6, 0)
    # the tower in the middle: shelves, light, glass
    for y in range(0, 4):
        for x in range(4, 7):
            for z in range(-16, -13):
                if y < 1:
                    h.put("books", x, y, z)
                    h.box((x, 1, z), (x + 1, 1.5, z + 1), L("bookshelf"), uv=(0, 8, 16, 16))
    h.box((3.75, 1.5, -16.25), (7.25, 1.75, -12.75), L("quartz_block_top"))
    showcase(h, 4, 1.75, -16, 3, 2.75)
    h.lamps.append(((5.5, 2.1, -14.5), (2.2, 3.4, 3.6), 0.3, 0.3))
    # two rows of computers, stepping away
    for row, (z, x0, x1) in enumerate(((-12, 12, 18), (-17, 13, 21))):
        desk(h, x0, z, x1, z + 2, 0)
        for x in range(x0, x1, 1):
            if (x + row) % 2 == 0 or row == 1:
                computer(h, x, 1.0, z, (x * 3 + row) % 5)
    # the wall of light at the back
    for x in range(8, 20):
        for y in range(0, 8):
            edge = x in (8, 19) or y in (0, 1, 7)
            h.put("quartz" if edge else "panel", x, y, -27)
    for x in range(10, 19, 2):
        for y in (3, 5):
            h.lamps.append(((x, y + 0.5, -25.7), (0.25, 0.8, 1.5), 0.5, 0.4))
    # rope railing along the aisle and round the booth's corner
    ropes(h, [(-0.5, z) for z in range(-27, -9, 3)] + [(-0.5, -8.5), (2.5, -7.5)])
    # a warm lamp on the gallery for the counter's front
    h.lamps.append(((-1.5, 8.5, -3.0), (13, 14, 17), 0.3, 0.3))
    carpet(h, -5, Z0, -3, -30, L("wool_colored_red"))


def item(h, name, centre, size, obj, c=1):
    """An item as the hand holds it: its picture one texel thick."""
    L = h.L
    px = L.image("items/" + name)[:16, :16, 3] > 127
    layer = L("items/" + name)
    k = size / 16
    at = lambda x, y, z: np.array(centre) + ((x - 8) * k, (8 - y) * k, z * k)
    opt = dict(obj=obj, c=c, bake=False)
    for z, n, flip in ((0.5, (0, 0, 1), False), (-0.5, (0, 0, -1), True)):
        q = [at(0, 16, z), at(16, 16, z), at(16, 0, z), at(0, 0, z)]
        uv = [(0, 1), (1, 1), (1, 0), (0, 0)]
        if flip:
            q, uv = [q[1], q[0], q[3], q[2]], [uv[1], uv[0], uv[3], uv[2]]
        h.quad(q, uv, n, layer, kind=CUTOUT, **opt)
    for y in range(16):
        for x in range(16):
            if not px[y, x]:
                continue
            mid = ((x + 0.5) / 16, (y + 0.5) / 16)
            for dx, dy, n in ((1, 0, (1, 0, 0)), (-1, 0, (-1, 0, 0)), (0, -1, (0, 1, 0)), (0, 1, (0, -1, 0))):
                if 0 <= x + dx < 16 and 0 <= y + dy < 16 and px[y + dy, x + dx]:
                    continue
                if dx:
                    e = x + (dx > 0)
                    q = [at(e, y + 1, 0.5 * dx), at(e, y + 1, -0.5 * dx), at(e, y, -0.5 * dx), at(e, y, 0.5 * dx)]
                else:
                    e = y + (dy > 0)
                    s = -dy
                    q = [at(x, e, 0.5 * s), at(x + 1, e, 0.5 * s), at(x + 1, e, -0.5 * s), at(x, e, -0.5 * s)]
                h.quad(q, [mid] * 4, n, layer, kind=CUTOUT, **opt)


def showcase(h, x, y, z, w, tall):
    """A glass case on a lit floor, a sword turning in it."""
    L = h.L
    for i in range(w):
        for j in range(w):
            h.box((x + i, y - 0.01, z + j), (x + i + 1, y + 0.05, z + j + 1), L("sea_lantern"), faces=[2],
                  occlude=False, mat=EMIT, a=44, b=1, bake=False)
    glass = L("glass_light_blue")
    for f in (0, 1, 4, 5):
        for i in range(w):
            for j in range(int(np.ceil(tall))):
                top = min(j + 1, tall)
                a, b = [x, y + j, z], [x + w, y + top, z + w]
                axis = 2 if f in (0, 1) else 0
                a[axis], b[axis] = (z if axis == 2 else x) + i, (z if axis == 2 else x) + i + 1
                h.box(a, b, glass, faces=[f], uv=(0, 0, 16, 16 * (top - j)), occlude=False, kind=BLEND, mat=GLASS)
    h.box((x - 0.2, y + tall, z - 0.2), (x + w + 0.2, y + tall + 0.25, z + w + 0.2), L("quartz_block_top"))
    item(h, "diamond_sword", (x + w / 2, y + tall / 2 + 0.05, z + w / 2), 2.1, 2)


def banners(h, L):
    """Wool banners under the right gallery's edge, a creeper's face on every second one."""
    face = L("entity/creeper/creeper", (8, 8, 8, 8))
    for n, (x, z, wool) in enumerate(((17.6, -11.5, "red"), (19.6, -11.5, "purple"), (17.9, -19.5, "blue"),
                                      (19.9, -19.5, "red"), (17.9, -35.5, "purple"), (17.9, -43.5, "blue"),
                                      (17.9, -51.5, "red"))):
        for y in (3.4, 4.4):
            h.box((x, y, z), (x + 1.5, y + 1, z + 0.06), L(f"wool_colored_{wool}"), uv=(0, 0, 24, 16),
                  faces=[0, 1, 4] + ([3] if y < 4 else []), occlude=False)
        h.box((x - 0.1, 5.4, z - 0.04), (x + 1.6, 5.5, z + 0.1), L("planks_big_oak"), occlude=False)
        for s in (0.1, 1.3):
            h.box((x + s, 5.5, z), (x + s + 0.06, 6, z + 0.06), L("iron_block"), uv=(0, 0, 1, 8), occlude=False)
        if n % 2 == 0:
            h.box((x + 0.25, 3.95, z + 0.06), (x + 1.25, 4.95, z + 0.07), face, uv=(0, 0, 8, 8), faces=[4],
                  occlude=False)
        h.lamps.append(((x + 0.75, 5.2, z + 1.6), (3.4, 2.8, 2.2), 0.2, 0.2))


def bat(h):
    """A bat, drawn in its own space (16 texels to a unit, y up, looking along -z): the shader flies it
    through the hall now and then. Objects: 3 the head, 4 the body, 5 and 6 the wings, 7 and 8 their
    outer halves."""
    tex = "entity/bat"
    def part(obj, origin, size, offset, at=(0, 0, 0)):
        go = lambda p: (np.asarray(p, float) + at) * (-1, -1, 1) / 16
        model_box(h, h.L, origin, size, tex, offset, go, obj=obj, c=2, kind=CUTOUT, bake=False)
    part(3, (-3, -3, -3), (6, 6, 6), (0, 0))
    part(3, (-4, -6, -2), (3, 4, 1), (24, 0))
    part(3, (1, -6, -2), (3, 4, 1), (24, 0))
    part(4, (-3, 4, -3), (6, 12, 6), (0, 16))
    part(4, (-5, 16, 0), (10, 6, 1), (0, 34))
    part(5, (-12, 1, 1.5), (10, 16, 1), (42, 0))
    part(6, (2, 1, 1.5), (10, 16, 1), (42, 0))
    part(7, (-8, 1, 0), (8, 12, 1), (24, 16), (-12, 1, 1.5))
    part(8, (0, 1, 0), (8, 12, 1), (24, 16), (12, 1, 1.5))


def booths(h, L):
    """The closed, darker booths along both sides."""
    rng = np.random.default_rng(11)
    plan = [(-16, -20, "wall", "wool_gray"), (-16, -36, "cyan", "wool_red"), (9, -44, "silver", "wool_blue"),
            (-16, -52, "silver", "wool_blue"), (9, -62, "red", "wool_gray"), (-16, -70, "cyan", "wool_blue"),
            (9, -80, "silver", "wool_red")]
    for n, (x0, z0, wall, cloth) in enumerate(plan):
        platform(h, x0, z0, x0 + 8, z0 + 10, cloth, "cyan")
        back = x0 if x0 < 0 else x0 + 7
        for z in range(z0, z0 + 10):
            for y in range(0, 4):
                h.put(wall, back, y, z)
            h.box((back, 4, z), (back + 1, 4.5, z + 1), L("stone_slab_top"))
        for i, z in enumerate(range(z0 + 1, z0 + 9, 2)):
            x = x0 + 4
            h.put("cyan", x, 0, z)
            if n == 0 and i in (0, 3):
                h.put("wool_gray", x, 1, z)  # under a dust cover
            else:
                computer(h, x, 1, z, i % 5, facing=0 if x0 < 0 else 1, on=rng.random() < 0.6 or n == 0)
        if n:
            h.put("lantern", x0 + (1 if x0 < 0 else 6), 2, z0 + 5)
            h.lamps.append(((x0 + (2.6 if x0 < 0 else 5.4), 2.5, z0 + 5.5), (0.6, 1.0, 1.05), 0.4, 0.2))
        for (dx, dz) in ((1, 1), (1, 8)):
            px = x0 + dx if x0 < 0 else x0 + 7 - dx
            h.put("spruce", px, 0, z0 + dz)
            h.put("leaves", px, 1, z0 + dz)
            h.put("leaves", px, 2, z0 + dz)
