"""The hall's sails: their shapes, their lamps, their steel and where they hang."""
import numpy as np

from cloth import Shape, Spot, bezier, unit


def hero_surface(s, t):
    """A broad sheet hung like a hammock, one end swinging up: bent along its length, almost straight
    across, and turned to the viewer all the way to its end."""
    path = [(-4.4, 15.2, -21.0), (0.6, 6.9, -18.5), (11.8, 6.0, -15.4), (15.8, 14.6, -15.0)]
    c = bezier(path, s)
    e = 1e-3
    along = unit(bezier(path, np.minimum(s + e, 1)) - bezier(path, np.maximum(s - e, 0)))
    # across: up, the upper edge leaning out over the viewer
    across = unit(np.array([-0.10, 0.88, 0.46]) * np.ones_like(c))
    across = unit(across - along * (across * along).sum(-1, keepdims=True))
    towards = unit(np.cross(np.array([-0.15, -0.46, 0.88]) * np.ones_like(c), along))
    turn = np.interp(s, [0, 0.55, 1], [0, 0, 0.8])[..., None]
    across = unit(across * (1 - turn) + towards * turn)
    across = unit(across - along * (across * along).sum(-1, keepdims=True))
    out = np.cross(along, across)
    half = (3.1 + 0.6 * np.sin(np.pi * np.clip(s, 0, 1)))[..., None]
    v = (t * 2 - 1)[..., None]
    return c + across * half * v + out * 0.55 * (1 - v * v)


def awning_surface(s, t):
    """A quarter pipe leaning over a booth: its hollow side towards +z, ten blocks wide."""
    a = t * 1.45
    x = (s - 0.5) * 11.0
    bow = 0.9 * (1 - (2 * s - 1) ** 2)
    y = 5.4 * np.sin(a) + 0.5 * bow * t
    z = 4.6 * (1 - np.cos(a)) - bow
    return np.stack([x, y, z], -1)


def shapes():
    return [Shape("hero", hero_surface, 8, wind=-0.35, slack=1.002),
            Shape("awning", awning_surface, 8, wind=-0.35, slack=1.002, seed=2)]


# ---- light on the cloth: channel 0 blue floods, 1 red floods, 2 pale lamps behind, 3 the hall

def tubes(shape):
    """The steel behind the cloth: (points, radius) of every rib and of the spine that joins them."""
    out = []
    n = unit(np.cross(np.gradient(shape.rest(), axis=0), np.gradient(shape.rest(), axis=1)))
    step = (n.shape[0] - 1) // shape.panels
    for k in range(shape.panels + 1):
        line = shape.rest()[k * step, ::8] - n[k * step, ::8] * 0.17
        line = np.concatenate([[line[0] + (line[0] - line[1]) * 0.5], line,
                               [line[-1] + (line[-1] - line[-2]) * 0.5]])
        out.append((line, 0.055))
    mid = shape.rest()[::8, 64] - n[::8, 64] * 0.75
    out.append((mid, 0.07))
    return out


def spots(shape):
    s = lambda u, v: shape.surface(np.array(u, float), np.array(v, float))
    out = []
    if shape.name == "hero":
        # blue floods from the ground, pools of a paler blue from the row of lamps on the upper edge,
        # red from both ends, and lamps behind that draw the ribs on the cloth
        for i, x in enumerate((-1.5, 3.0, 7.0, 11.0)):
            out.append(Spot((x, 1.2, -8.0), s(0.17 + 0.19 * i, 0.20), 23, 560, 0, 0.15))
        for lamp, at in hero_lamps(shape):
            out.append(Spot(lamp, at, 36, 15.0, 2, 0.06, 0.6))
        out.append(Spot((15.5, 2.0, -9.5), s(0.84, 0.35), 24, 260, 1, 0.15))
        out.append(Spot((20.5, 9.0, -11.5), s(0.97, 0.5), 32, 130, 1, 0.15))
        out.append(Spot((-6.5, 5.0, -14.5), s(0.02, 0.4), 34, 110, 1, 0.15))
        # behind the cloth: the further away a lamp, the wider and softer its pool of light
        for u, v, k, away in ((0.13, 0.52, 26, 2.1), (0.29, 0.40, 40, 2.1), (0.50, 0.24, 92, 3.7), (0.72, 0.36, 30, 2.1),
                              (0.88, 0.5, 30, 2.1)):
            p, q = s(u, v), s(u, v + 0.05)
            out.append(Spot(p + unit(np.cross(q - p, s(u + 0.02, v) - p)) * away, p, 62, k * 0.5, 0, 0.16, 0.9))
    else:
        for u in (0.12, 0.31, 0.5, 0.69, 0.88):
            top, low = s(u, 1.0), s(u, 0.35)
            out.append(Spot(top + (0, 0.1, 1.0), low, 34, 30, 0, 0.1))
        for u in (0.2, 0.8):
            out.append(Spot(s(u, 0) + (0, -0.6, 4.4), s(u, 0.25), 36, 30, 1, 0.12))
        out.append(Spot(s(0.5, 0.6) + (0, 1.0, -3.0), s(0.5, 0.5), 60, 12, 2, 0.4))
    return out


def hero_lamps(shape):
    """The lamps on the bar before the hero's upper edge: where they are and what they point at."""
    s = lambda u, v: shape.surface(np.array(u, float), np.array(v, float))
    out = []
    for k in range(9):
        u = 0.055 + k * 0.1113
        edge, low = s(u, 1.0), s(u, 0.5)
        up = unit(edge - low)
        side = unit(s(min(u + 0.01, 1), 0.5) - s(u - 0.01, 0.5))
        front = np.cross(side, up)
        out.append((edge + front * 1.05 + up * 0.35, s(u, 0.62)))
    return out


def shine(shape):
    from cloth import MH, MW, light
    p, n, front, back = light(shape, spots(shape), tubes(shape))
    g = p.reshape(MW, MH, 3)
    area = np.linalg.norm(np.cross(np.gradient(g, axis=0), np.gradient(g, axis=1)), axis=-1).ravel()
    return p, n, front, back, area


# ---- where they hang

AWNINGS = [  # x, y, z, turn
    ((14.0, 3.6, -30.0), -0.42),
    ((-13.5, 4.2, -38.0), 0.62),
    ((13.0, 4.6, -50.0), -0.6),
    ((-13.5, 4.8, -62.0), 0.6),
    ((13.0, 5.0, -76.0), -0.55),
]


def matrix(place):
    (x, y, z), turn = place
    c, s = np.cos(turn), np.sin(turn)
    return np.array([[c, 0, s, x], [0, 1, 0, y], [-s, 0, c, z]])


def placer(m):
    return lambda p: np.asarray(p, float) @ m[:, :3].T + m[:, 3]


def instances():
    out = [("hero", placer(np.eye(3, 4)), 0, 2048)]
    out += [("awning", placer(matrix(a)), 2, 1024) for a in AWNINGS]
    return out


def cloud():
    """Points on every sail in the hall, half a block apart or closer."""
    s, t = np.meshgrid(np.linspace(0, 1, 49), np.linspace(0, 1, 17), indexing="ij")
    by_name = {shape.name: shape.surface(s, t).reshape(-1, 3) for shape in shapes()}
    return np.concatenate([place(by_name[name]) for name, place, _, _ in instances()])


def relief(shape):
    """How the fine cloth's normals lean off the drawn grid's: (along s, across, -, -)."""
    from cloth import MH, MW, lerp_grid
    u, v = np.meshgrid((np.arange(MW) + 0.5) / MW, (np.arange(MH) + 0.5) / MH, indexing="ij")
    fine = unit(lerp_grid(shape.normals(), u, v))
    x = shape.x[::2, ::2]
    coarse = np.repeat(np.repeat(unit(np.cross(np.gradient(x, axis=0), np.gradient(x, axis=1))), 2, 0), 2, 1)
    coarse = unit(lerp_grid(coarse[:257, :129], u, v))
    ds = unit(lerp_grid(np.gradient(shape.x, axis=0), u, v))
    ds = unit(ds - coarse * (ds * coarse).sum(-1, keepdims=True))
    dt = np.cross(coarse, ds)
    lean = np.stack([(fine * ds).sum(-1), (fine * dt).sum(-1)], -1)
    out = np.zeros((MW, MH, 4), np.uint8)
    out[..., :2] = np.clip(np.round(127.5 + lean * 200), 0, 255)
    out[..., 3] = 255
    return out.transpose(1, 0, 2)[::-1]


# ---- steel, cables and lamps in the hall

def line(h, a, b, radius, colour):
    """A round bar or a cable from a to b: the shader turns it to the eye and rounds it."""
    from blocks import CUTOUT, LINE
    a, b = np.asarray(a, float), np.asarray(b, float)
    d = unit(b - a)
    h.quad([a, a, b, b], [(-1, radius), (1, radius), (1, radius), (-1, radius)], d, h.L("iron_block"),
           mat=LINE, a=colour, b=int(round(radius * 1000)), kind=CUTOUT, bake=False)


def can(h, at, aim, size=0.17, glow=170):
    """A small square lamp, its lit face towards `aim`."""
    from blocks import EMIT
    d = unit(np.asarray(aim, float) - at)
    x = unit(np.cross(d, (0.0, 1.0, 0.0)))
    y = np.cross(x, d)
    m = np.stack([x, y, -d], 1)
    turn = lambda p: m @ np.asarray(p, float) + at
    L = h.L
    k = size
    dark, lit = L("iron_block"), L("redstone_lamp_on")
    h.box((-k, -k, -k * 1.5), (k, k, k * 1.5), [dark, dark, dark, dark, dark, None], uv=(4, 4, 12, 12),
          rot=turn, occlude=False, b=5)
    h.box((-k, -k, -k * 1.5), (k, k, k * 1.5), lit, uv=(5, 5, 11, 11), faces=[5], rot=turn, occlude=False,
          mat=EMIT, a=glow, b=2, bake=False)


def hang(h, L):
    """The sails' steel: ribs, cables to the roof, posts and lamps."""
    hero = shapes()[0]
    ribs = tubes(hero)
    for pts, radius in ribs:
        for a, b in zip(pts[:-1], pts[1:]):
            line(h, a, b, radius, 0)
    tops = [r[0][-1] for r in ribs[:-1]]
    lows = [r[0][0] for r in ribs[:-1]]
    # the bar before the upper edge, its arms and its lamps
    lamps = hero_lamps(hero)
    for (a, _), (b, _) in zip(lamps[:-1], lamps[1:]):
        line(h, a, b, 0.045, 0)
    for k, (at, aim) in enumerate(lamps):
        edge = hero.surface(np.array(0.055 + k * 0.1113), np.array(1.0))
        line(h, at, edge, 0.03, 0)
        can(h, at, aim)
    # a rope along both ends
    for pts, _ in (ribs[0], ribs[-2]):
        back = unit(np.cross(pts[-1] - pts[0], ribs[4][0][8] - ribs[3][0][8]))
        for a, b in zip(pts[1:-2], pts[2:-1]):
            line(h, a - back * 0.12, b - back * 0.12, 0.045, 3)
    # cables: from every second rib's upper end, gathered at three points of the roof
    roof = [(-3.5, 19.0, -20.5), (6.5, 20.5, -20.5), (15.5, 18.6, -20.5)]
    for k, t in enumerate(tops):
        r = roof[0 if k < 3 else 1 if k < 7 else 2]
        line(h, t, r, 0.018, 1)
    for k in (0, 8):
        line(h, lows[k], roof[0 if k == 0 else 2], 0.018, 1)
    awn = shapes()[1]
    for a in AWNINGS:
        go = placer(matrix(a))
        for pts, radius in tubes(awn):
            w = go(pts)
            for p, q in zip(w[:-1], w[1:]):
                line(h, p, q, radius, 0)
        surf = lambda u, v: go(awn.surface(np.array(u, float), np.array(v, float)))
        # a bar along the upper edge with its lamps
        for i in range(8):
            line(h, surf(i / 8, 1.0) + (0, 0.35, 0), surf((i + 1) / 8, 1.0) + (0, 0.35, 0), 0.06, 0)
        for u in (0.02, 0.98):
            foot = surf(u, 0.02)
            line(h, foot, (foot[0], 0, foot[2]), 0.09, 0)
            top = surf(u, 1.0)
            line(h, top, (top[0], 17, top[2] - 1), 0.02, 1)


# ---- numbers for the shader (see `params` in expo.wgsl)

def params(eye, fov, target, aspect, top, scales, inlay):
    p = np.zeros((128, 4), np.float32)
    p[0] = (*eye, fov)
    p[1] = (*target, aspect)
    p[2], p[3] = (0.75, 0.22, 0.35, 0), (53, 41, 67, 1)
    p[4], p[5] = (0.55, 0.30, 0, 0), (71, 59, 1, 1)
    p[6], p[7] = top[:4], top[4:]
    for i, s in enumerate(scales):
        p[16 + i] = s
    p[20] = (len(instances()), 8, 0, 0)
    p[23] = (5.5, 3.175, -14.5, 0)  # the exhibit's middle
    p[22] = (inlay, 0, 0, 0)  # the checkered floor's second texture
    # shining centres for the haze: place, strength, channel
    at = [((6.5, 7.6, -14.5), 1.0, 0), ((14.5, 13.0, -14.5), 0.55, 1)]
    at += [((a[0][0], a[0][1] + 3, a[0][2] + 2), 0.55, 2) for a in AWNINGS]
    for i, (c, k, ch) in enumerate(at):
        p[24 + 2 * i] = (*c, k)
        p[25 + 2 * i] = (ch, 0, 0, 0)
    p[21] = (len(at), 0, 0, 0)
    rows = [(np.eye(3, 4), 0, 0)] + [(matrix(a), 1, i + 1) for i, a in enumerate(AWNINGS)]
    for i, (m, shape, phase) in enumerate(rows):
        p[40 + 4 * i:43 + 4 * i] = m
        p[43 + 4 * i] = (shape, phase, 0 if shape == 0 else 2, 0)
    return p
