"""The sails: fabric between curved ribs, simulated until it hangs still, then lit.

A sail is a grid of points (s along the sail, t across it). Curved tubes (ribs) hold it at every
panel seam, laced on at eyelets; between them the cloth is free: a little slack, a little wind and
its own weight give it cushions, scalloped edges and the small folds that run from the eyelets.
"""
import numba as nb
import numpy as np

GW, GH = 257, 129        # the simulation's grid
MW, MH = 256, 128        # the maps' texels


def unit(v):
    return v / np.linalg.norm(v, axis=-1, keepdims=True)


def bezier(points, t):
    p = [np.asarray(q, float) for q in points]
    t = np.asarray(t, float)[..., None]
    while len(p) > 1:
        p = [a + (b - a) * t for a, b in zip(p, p[1:])]
    return p[0]


class Shape:
    """`surface(s, t)`: where the ribs run; `panels`: ribs every GW / panels points."""

    def __init__(self, name, surface, panels, wind=1.0, slack=1.006, seed=1):
        self.name, self.surface, self.panels = name, surface, panels
        self.wind, self.slack, self.seed = wind, slack, seed

    def key(self):
        """Names the simulation's inputs, for a cache."""
        import hashlib
        parts = self.rest().tobytes() + repr((self.panels, self.wind, self.slack, self.seed)).encode()
        parts += open(__file__, "rb").read().split(b"\ndef lerp_grid")[0]
        return hashlib.sha1(parts).hexdigest()[:12]

    def rest(self):
        s, t = np.meshgrid(np.linspace(0, 1, GW), np.linspace(0, 1, GH), indexing="ij")
        return self.surface(s, t)

    def simulate(self, steps=1400):
        step = (GW - 1) // self.panels
        ribs = self.rest()
        x = ribs.copy()
        # flat between the ribs to begin with
        for k in range(self.panels):
            a, b = k * step, (k + 1) * step
            f = np.linspace(0, 1, step + 1)[:, None, None]
            x[a:b + 1] = ribs[a] * (1 - f) + ribs[b] * f
        chord = x.copy()
        rng = np.random.default_rng(self.seed)
        ls = np.linalg.norm(np.diff(chord, axis=0), axis=-1) * self.slack
        lt = np.linalg.norm(np.diff(chord, axis=1), axis=-1) * 1.004
        # the edges carry a cord a little shorter than the cloth
        ls[:, 0] *= 0.985
        ls[:, -1] *= 0.985
        ld = np.linalg.norm(chord[1:, 1:] - chord[:-1, :-1], axis=-1) * 1.004
        le = np.linalg.norm(chord[1:, :-1] - chord[:-1, 1:], axis=-1) * 1.004
        free = np.ones((GW, GH))
        for k in range(self.panels + 1):
            at = 0
            while at < GH:
                free[k * step, at] = 0
                at += int(rng.integers(6, 15))
            free[k * step, [0, 1, -2, -1]] = 0
        free[[0, -1]] = 0  # both ends are sewn round their ribs
        n = unit(np.cross(np.gradient(chord, axis=0), np.gradient(chord, axis=1)))
        x += n * (rng.random((GW, GH, 1)) - 0.5) * 0.004 * free[..., None]
        dt = np.linalg.norm(chord[1, 0] - chord[0, 0])
        out = _relax(x.astype(np.float64), free, ls, lt, ld, le, steps, self.wind * 2.2e-4 * dt / 0.09)
        self.x = out
        self.ribs = [ribs[k * step] for k in range(self.panels + 1)]
        return self

    def normals(self):
        return unit(np.cross(np.gradient(self.x, axis=0), np.gradient(self.x, axis=1)))


@nb.njit(cache=True, fastmath=True)
def _pull(x, w, i, j, k, l, rest, stiff):
    wa, wb = w[i, j], w[k, l]
    ws = wa + wb
    if ws == 0:
        return
    dx, dy, dz = x[k, l, 0] - x[i, j, 0], x[k, l, 1] - x[i, j, 1], x[k, l, 2] - x[i, j, 2]
    d = np.sqrt(dx * dx + dy * dy + dz * dz) + 1e-12
    c = (d - rest) / d / ws * stiff
    x[i, j, 0] += wa * c * dx
    x[i, j, 1] += wa * c * dy
    x[i, j, 2] += wa * c * dz
    x[k, l, 0] -= wb * c * dx
    x[k, l, 1] -= wb * c * dy
    x[k, l, 2] -= wb * c * dz


@nb.njit(cache=True, fastmath=True)
def _relax(x, w, ls, lt, ld, le, steps, wind):
    nx, ny = w.shape
    prev = x.copy()
    for step in range(steps):
        damp = 0.97 if step < steps * 0.7 else 0.9
        for i in range(nx):
            for j in range(ny):
                if w[i, j] == 0:
                    continue
                a, b = max(i - 1, 0), min(i + 1, nx - 1)
                c, d = max(j - 1, 0), min(j + 1, ny - 1)
                ux, uy, uz = x[b, j, 0] - x[a, j, 0], x[b, j, 1] - x[a, j, 1], x[b, j, 2] - x[a, j, 2]
                vx, vy, vz = x[i, d, 0] - x[i, c, 0], x[i, d, 1] - x[i, c, 1], x[i, d, 2] - x[i, c, 2]
                px, py, pz = uy * vz - uz * vy, uz * vx - ux * vz, ux * vy - uy * vx
                l = 1 / (np.sqrt(px * px + py * py + pz * pz) + 1e-12)
                for k, f in ((0, px * l * wind), (1, py * l * wind - wind * 0.35), (2, pz * l * wind)):
                    old = x[i, j, k]
                    x[i, j, k] += (old - prev[i, j, k]) * damp + f
                    prev[i, j, k] = old
        for sweep in range(6):
            for i in range(nx):
                for j in range(ny):
                    if i + 1 < nx:
                        _pull(x, w, i, j, i + 1, j, ls[i, j], 1.0)
                    if j + 1 < ny:
                        _pull(x, w, i, j, i, j + 1, lt[i, j], 1.0)
                    if i + 1 < nx and j + 1 < ny:
                        _pull(x, w, i, j, i + 1, j + 1, ld[i, j], 0.25)
                        _pull(x, w, i, j + 1, i + 1, j, le[i, j], 0.25)
            # bending: every second point stays at its distance
            for i in range(nx):
                for j in range(ny):
                    if i + 2 < nx:
                        r = ls[i, j] + ls[i + 1, j]
                        _pull(x, w, i, j, i + 2, j, r, 0.05)
                    if j + 2 < ny:
                        r = lt[i, j] + lt[i, j + 1]
                        _pull(x, w, i, j, i, j + 2, r, 0.05)
    return x


def lerp_grid(g, u, v):
    """Bilinear look-up in a (GW, GH, k) grid at u, v in 0..1."""
    x, y = np.clip(u, 0, 1) * (GW - 1), np.clip(v, 0, 1) * (GH - 1)
    i, j = np.minimum(x.astype(int), GW - 2), np.minimum(y.astype(int), GH - 2)
    f, h = (x - i)[..., None], (y - j)[..., None]
    return ((g[i, j] * (1 - f) + g[i + 1, j] * f) * (1 - h)
            + (g[i, j + 1] * (1 - f) + g[i + 1, j + 1] * f) * h)


class Spot:
    """A spotlight on the cloth: where, at what, how wide (degrees), how strong, which channel."""

    def __init__(self, pos, at, half, power, channel, radius=0.12, soft=0.45):
        self.pos, self.dir = np.asarray(pos, float), unit(np.asarray(at, float) - np.asarray(pos, float))
        self.half, self.power, self.channel, self.radius, self.soft = np.radians(half), power, channel, radius, soft


@nb.njit(parallel=True, cache=True, fastmath=True)
def _shade(p, n, spots, caps, samples):
    """Light on both sides of the cloth: (texels, side, channel). caps: tubes that cast shadows."""
    m = p.shape[0]
    out = np.zeros((m, 2, 4))
    for i in nb.prange(m):
        np.random.seed(i * 7 + 3)
        for q in range(spots.shape[0]):
            lx, ly, lz, ax, ay, az, half, power, ch, radius, soft = spots[q]
            total0, total1 = 0.0, 0.0
            for r in range(samples):
                a, b = np.random.random() * 6.2831853, np.random.random() * 2 - 1
                ss = np.sqrt(1 - b * b)
                sx, sy, sz = lx + radius * ss * np.cos(a), ly + radius * b, lz + radius * ss * np.sin(a)
                vx, vy, vz = sx - p[i, 0], sy - p[i, 1], sz - p[i, 2]
                d2 = vx * vx + vy * vy + vz * vz
                d = np.sqrt(d2)
                vx, vy, vz = vx / d, vy / d, vz / d
                cone = -(vx * ax + vy * ay + vz * az)
                ang = np.arccos(min(1.0, max(-1.0, cone))) / half
                if ang >= 1:
                    continue
                e = min(1.0, (1 - ang) / soft)
                e = e * e * (3 - 2 * e)
                # a lamp's beam is brighter in its middle
                e *= 0.35 + 0.65 * np.exp(-ang * ang * 3.0)
                cs = vx * n[i, 0] + vy * n[i, 1] + vz * n[i, 2]
                blocked = False
                for c in range(caps.shape[0]):
                    # nearest distance between the ray and the tube's axis
                    ux, uy, uz = caps[c, 3], caps[c, 4], caps[c, 5]
                    wx, wy, wz = p[i, 0] - caps[c, 0], p[i, 1] - caps[c, 1], p[i, 2] - caps[c, 2]
                    bb = vx * ux + vy * uy + vz * uz
                    cc = ux * ux + uy * uy + uz * uz
                    dd = vx * wx + vy * wy + vz * wz
                    ee = ux * wx + uy * wy + uz * wz
                    den = cc - bb * bb
                    if den < 1e-9:
                        continue
                    tt = min(1.0, max(0.0, (ee - bb * dd) / den))
                    rs = bb * tt - dd
                    if rs < 0.06 or rs > d:
                        continue
                    gx = wx + vx * rs - ux * tt
                    gy = wy + vy * rs - uy * tt
                    gz = wz + vz * rs - uz * tt
                    if gx * gx + gy * gy + gz * gz < caps[c, 6] * caps[c, 6]:
                        blocked = True
                        break
                if blocked:
                    continue
                v = power * e * abs(cs) / d2
                if cs > 0:
                    total0 += v
                else:
                    total1 += v
            out[i, 0, int(ch)] += total0 / samples
            out[i, 1, int(ch)] += total1 / samples
    return out


def light(shape, spots, tubes, samples=48):
    """Radiance of the cloth on its front and back for every map texel and channel."""
    u, v = np.meshgrid((np.arange(MW) + 0.5) / MW, (np.arange(MH) + 0.5) / MH, indexing="ij")
    p = lerp_grid(shape.x, u, v).reshape(-1, 3)
    n = unit(lerp_grid(shape.normals(), u, v)).reshape(-1, 3)
    flat = np.array([(*s.pos, *s.dir, s.half, s.power, s.channel, s.radius, s.soft) for s in spots])
    caps = []
    for line, radius in tubes:
        for a, b in zip(line[:-1], line[1:]):
            caps.append((*a, *(b - a), radius))
    e = _shade(p, n, flat, np.array(caps or [(0,) * 7], float), samples)
    # cloth: reflects half, lets a third through (yarns and coating scatter it evenly)
    front = (0.50 * e[:, 0] + 0.34 * e[:, 1]) / np.pi
    back = (0.50 * e[:, 1] + 0.34 * e[:, 0]) / np.pi
    return p, n, front, back
