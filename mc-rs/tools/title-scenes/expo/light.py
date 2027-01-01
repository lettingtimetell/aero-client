"""The light: a small path tracer over the voxel hall.

Eight channels are traced side by side: 0 and 1 the hero sail's two colours, 2 and 3 the other
sails', 4 to 6 the hall's own lamps in red, green and blue, 7 the window. The sails are area lights
(their radiance is known before the hall is traced), the lamps are small spheres, shining blocks are
found by the rays themselves. Bounced light comes from a cache of every block face's radiosity that
each pass over the hall refines.
"""
import numba as nb
import numpy as np

CH = 8
f4 = np.float32
FAST = dict(fastmath=True, cache=True, nogil=True)


@nb.njit(**FAST)
def _box(ox, oy, oz, ix, iy, iz, b, tmax):
    """Distance to a box and the face hit, or -1."""
    t0, t1, face = 1e-4, tmax, -1
    for k in range(3):
        o, i = (ox, ix) if k == 0 else ((oy, iy) if k == 1 else (oz, iz))
        a, c = (b[k] - o) * i, (b[k + 3] - o) * i
        near, far = (a, c) if a < c else (c, a)
        if near > t0:
            t0 = near
            face = 2 * k + (0 if i < 0 else 1)
        if far < t1:
            t1 = far
        if t0 > t1:
            return -1.0, -1
    if face < 0:
        return -1.0, -1
    return t0, face


@nb.njit(**FAST)
def trace(kind, start, count, boxes, lo, ox, oy, oz, dx, dy, dz, tmax):
    """The first thing a ray hits: distance, cell and face (0..5), or face -1 for nothing."""
    eps = 1e-9
    dx = dx if abs(dx) > eps else eps
    dy = dy if abs(dy) > eps else eps
    dz = dz if abs(dz) > eps else eps
    ix, iy, iz = 1 / dx, 1 / dy, 1 / dz
    x, y, z = int(np.floor(ox)), int(np.floor(oy)), int(np.floor(oz))
    sx, sy, sz = (1 if dx > 0 else -1), (1 if dy > 0 else -1), (1 if dz > 0 else -1)
    tx = ((x + (dx > 0)) - ox) * ix
    ty = ((y + (dy > 0)) - oy) * iy
    tz = ((z + (dz > 0)) - oz) * iz
    ax, ay, az = abs(ix), abs(iy), abs(iz)
    face = -1
    t = 0.0
    nx, ny, nz = kind.shape
    for _ in range(400):
        cx, cy, cz = x - lo[0], y - lo[1], z - lo[2]
        if cx < 0 or cy < 0 or cz < 0 or cx >= nx or cy >= ny or cz >= nz:
            return tmax, 0, 0, 0, -1
        k = kind[cx, cy, cz]
        if k == 1 and face >= 0:
            return t, cx, cy, cz, face
        if k == 2:
            best, bf = tmax, -1
            s = start[cx, cy, cz]
            for i in range(s, s + count[cx, cy, cz]):
                h, hf = _box(ox, oy, oz, ix, iy, iz, boxes[i], best)
                if hf >= 0 and h < best:
                    best, bf = h, hf
            if bf >= 0:
                return best, cx, cy, cz, bf
        if tx < ty and tx < tz:
            t, tx, x, face = tx, tx + ax, x + sx, (1 if dx > 0 else 0)
        elif ty < tz:
            t, ty, y, face = ty, ty + ay, y + sy, (3 if dy > 0 else 2)
        else:
            t, tz, z, face = tz, tz + az, z + sz, (5 if dz > 0 else 4)
        if t > tmax:
            return tmax, 0, 0, 0, -1
    return tmax, 0, 0, 0, -1


@nb.njit(**FAST)
def inside(kind, start, count, boxes, lo, x, y, z):
    cx, cy, cz = int(np.floor(x)) - lo[0], int(np.floor(y)) - lo[1], int(np.floor(z)) - lo[2]
    if cx < 0 or cy < 0 or cz < 0 or cx >= kind.shape[0] or cy >= kind.shape[1] or cz >= kind.shape[2]:
        return True
    k = kind[cx, cy, cz]
    if k == 1:
        return True
    if k == 2:
        s = start[cx, cy, cz]
        for i in range(s, s + count[cx, cy, cz]):
            b = boxes[i]
            if b[0] < x < b[3] and b[1] < y < b[4] and b[2] < z < b[5]:
                return True
    return False


@nb.njit(parallel=True, fastmath=True, cache=True)
def gather(kind, start, count, boxes, lo, rad, texels, tangents, sail_pos, sail_nrm, sail_rad, sail_area,
           lamps, lamp_rgb, rays, seed, near_only):
    """Irradiance on every texel. texels: position, normal; tangents: the texel's half extents."""
    n = texels.shape[0]
    out = np.zeros((n, CH), f4)
    n_sail, n_lamp = sail_pos.shape[0], lamps.shape[0]
    for i in nb.prange(n):
        np.random.seed(seed + i)
        px, py, pz, nx, ny, nz = (texels[i, 0], texels[i, 1], texels[i, 2], texels[i, 3], texels[i, 4],
                                  texels[i, 5])
        # a frame round the normal
        if abs(ny) > 0.9:
            ux, uy, uz = 1.0, 0.0, 0.0
        else:
            ux, uy, uz = 0.0, 1.0, 0.0
        tx, ty, tz = uy * nz - uz * ny, uz * nx - ux * nz, ux * ny - uy * nx
        tl = 1 / np.sqrt(tx * tx + ty * ty + tz * tz)
        tx, ty, tz = tx * tl, ty * tl, tz * tl
        bx, by, bz = ny * tz - nz * ty, nz * tx - nx * tz, nx * ty - ny * tx
        acc = np.zeros(CH, np.float64)
        good = 0
        for r in range(rays):
            # a free point of the texel's square
            found = False
            for _ in range(8):
                j, k = np.random.random() * 2 - 1, np.random.random() * 2 - 1
                x = px + tangents[i, 0] * j + tangents[i, 3] * k + nx * 0.012
                y = py + tangents[i, 1] * j + tangents[i, 4] * k + ny * 0.012
                z = pz + tangents[i, 2] * j + tangents[i, 5] * k + nz * 0.012
                if not inside(kind, start, count, boxes, lo, x, y, z):
                    found = True
                    break
            if not found:
                if r > 8 and good == 0:
                    break
                continue
            good += 1
            # a point of a sail
            if n_sail > 0:
                s = int((r + np.random.random()) / rays * n_sail)
                s = min(s, n_sail - 1)
                vx, vy, vz = sail_pos[s, 0] - x, sail_pos[s, 1] - y, sail_pos[s, 2] - z
                d2 = vx * vx + vy * vy + vz * vz
                d = np.sqrt(d2)
                vx, vy, vz = vx / d, vy / d, vz / d
                cs = vx * nx + vy * ny + vz * nz
                if cs > 0:
                    cl = -(vx * sail_nrm[s, 0] + vy * sail_nrm[s, 1] + vz * sail_nrm[s, 2])
                    side = 0 if cl > 0 else 1
                    t, _, _, _, hf = trace(kind, start, count, boxes, lo, x, y, z, vx, vy, vz, d - 0.05)
                    if hf < 0:
                        w = cs * abs(cl) / max(d2, 0.25) * sail_area[s] * n_sail
                        for c in range(4):
                            acc[c] += w * sail_rad[s, side, c]
            # a lamp
            if n_lamp > 0:
                total = 0.0
                pick = np.random.random()
                pick_i, pick_w = -1, 0.0
                # choose by the unshadowed strength (weighted reservoir)
                for q in range(n_lamp):
                    vx, vy, vz = lamps[q, 0] - x, lamps[q, 1] - y, lamps[q, 2] - z
                    d2 = vx * vx + vy * vy + vz * vz
                    cs = vx * nx + vy * ny + vz * nz + lamps[q, 3] * np.sqrt(d2)
                    if cs <= 0:
                        continue
                    w = lamps[q, 4] / max(d2, 0.2)
                    total += w
                    if pick * total < w:
                        pick_i, pick_w = q, w
                        pick = pick * total / w
                    else:
                        pick = (pick * total - w) / max(total - w, 1e-9)
                if pick_i >= 0:
                    q = pick_i
                    rr = lamps[q, 3]
                    a, b = np.random.random() * 6.2831853, np.random.random() * 2 - 1
                    ss = np.sqrt(1 - b * b)
                    vx = lamps[q, 0] + rr * ss * np.cos(a) - x
                    vy = lamps[q, 1] + rr * b - y
                    vz = lamps[q, 2] + rr * ss * np.sin(a) - z
                    d2 = vx * vx + vy * vy + vz * vz
                    d = np.sqrt(d2)
                    vx, vy, vz = vx / d, vy / d, vz / d
                    cs = vx * nx + vy * ny + vz * nz
                    if cs > 0:
                        t, _, _, _, hf = trace(kind, start, count, boxes, lo, x, y, z, vx, vy, vz,
                                               d - lamps[q, 5])
                        if hf < 0:
                            w = cs / max(d2, 0.05) * total / pick_w
                            for c in range(3):
                                acc[4 + c] += w * lamp_rgb[q, c]
            # everything that bounces or shines, over the hemisphere
            u1 = (r + np.random.random()) / rays
            u2 = np.random.random() * 6.2831853
            sr, cr = np.sqrt(u1), np.sqrt(max(0.0, 1 - u1))
            a, b = sr * np.cos(u2), sr * np.sin(u2)
            vx, vy, vz = (tx * a + bx * b + nx * cr, ty * a + by * b + ny * cr, tz * a + bz * b + nz * cr)
            t, cx, cy, cz, hf = trace(kind, start, count, boxes, lo, x, y, z, vx, vy, vz, 120.0)
            if hf >= 0:
                for c in range(CH):
                    acc[c] += rad[cx, cy, cz, hf, c]
        if good > 0:
            for c in range(CH):
                out[i, c] = acc[c] / good
        else:
            out[i, 0] = -1.0
    return out


class Tracer:
    def __init__(self, hall, layers, extra_emission=None):
        ids = hall.ids
        self.lo = hall.lo.astype(np.int64)
        opaque = np.array([bool(d and d.cull) for d in hall.defs])
        kind = np.where(opaque[ids], 1, 0).astype(np.int32)
        shape = kind.shape
        cells = {}
        for b in hall.boxes:
            a0 = np.floor(np.array(b[:3]) + 1e-6).astype(int) - hall.lo
            a1 = np.ceil(np.array(b[3:]) - 1e-6).astype(int) - hall.lo
            for x in range(a0[0], a1[0]):
                for y in range(a0[1], a1[1]):
                    for z in range(a0[2], a1[2]):
                        if 0 <= x < shape[0] and 0 <= y < shape[1] and 0 <= z < shape[2]:
                            cells.setdefault((x, y, z), []).append(b)
        self.start = np.zeros(shape, np.int32)
        self.count = np.zeros(shape, np.int32)
        flat = []
        for cell, bs in cells.items():
            if kind[cell] == 1:
                continue
            kind[cell] = 2
            self.start[cell], self.count[cell] = len(flat), len(bs)
            flat += bs
        self.kind = kind
        self.boxes = np.array(flat or [(0,) * 6], np.float64)
        # albedo and shine of every block face
        alb = np.full((len(hall.defs), 6, 3), 0.3)
        emit = np.zeros((len(hall.defs), 6, CH))
        for i, d in enumerate(hall.defs):
            if d:
                for f in range(6):
                    alb[i, f] = layers.albedo(d.faces[f])
                    emit[i, f, 4:7] = d.emit[:3]
                    if len(d.emit) > 3:
                        emit[i, f, 7] = d.emit[3]
        a = alb[ids].astype(f4)
        self.albedo = np.stack([a[..., 2], a[..., 0], a[..., 2], a[..., 0], a[..., 0], a[..., 1], a[..., 2],
                                a[..., 2]], -1)
        # boxes in a cell bounce like light grey clay
        self.albedo[kind == 2] = 0.35
        self.emit = emit[ids].astype(f4)
        self.rad = self.emit.copy()
        self.lamps = np.array([(*p, r, max(c), s) for p, c, r, s in hall.lamps] or [(0,) * 6], np.float64)
        self.lamp_rgb = np.array([c for _, c, _, _ in hall.lamps] or [(0,) * 3], np.float64)
        if not hall.lamps:
            self.lamps = self.lamps[:0]
        self.sails = (np.zeros((0, 3)), np.zeros((0, 3)), np.zeros((0, 2, 4)), np.zeros(0))

    def set_sails(self, pos, nrm, rad, area):
        """The sails as shining points: position, normal, radiance on both sides, area."""
        self.sails = (pos.astype(np.float64), nrm.astype(np.float64), rad.astype(np.float64),
                      area.astype(np.float64))

    def gather(self, texels, tangents, rays, seed=1):
        return gather(self.kind, self.start, self.count, self.boxes, self.lo, self.rad, texels, tangents,
                      *self.sails, self.lamps, self.lamp_rgb, rays, seed, False)

    def refresh(self, irradiance, cells, faces):
        """The cache from the light on the texels: `cells` and `faces` say which block face each is on."""
        total = np.zeros((*self.kind.shape, 6, CH), np.float64)
        weight = np.zeros((*self.kind.shape, 6), np.float64)
        ok = irradiance[:, 0] >= 0
        ok &= ((cells >= 0) & (cells < np.array(self.kind.shape))).all(1)
        ix = (*cells[ok].T, faces[ok])
        np.add.at(total, ix, irradiance[ok])
        np.add.at(weight, ix, 1)
        mean = total / np.maximum(weight, 1)[..., None]
        self.rad = (self.emit + self.albedo * mean).astype(f4)
