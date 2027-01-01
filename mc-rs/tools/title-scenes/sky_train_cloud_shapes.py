"""Cumulus shapes for the Sky Train title scene: density grids that sky_train_cloud_render.py lights.

    python sky_train_cloud_shapes.py OUT_DIR [name ...]

Each cloud is a pile of spheres (big ones on a flat base, smaller ones budding from their upper
sides), roughened with billowing noise. Writes OUT_DIR/<name>.npy (float32, x right, y up,
z towards the viewer) and OUT_DIR/<name>.txt (the grid's size in cloud units).
"""
import sys
import numpy as np
from numba import njit, prange

# name: (seed, width, height, depth, big spheres, size of the big ones, kind)
CLOUDS = {
    # Seen from the side, near the horizon: tall heaps.
    "tower_a": (11, 1.60, 1.35, 1.0, 7, 0.40, "tower"),
    "tower_b": (23, 1.95, 1.20, 1.0, 9, 0.37, "tower"),
    "bank_a": (31, 2.6, 0.95, 1.0, 11, 0.33, "bank"),
    "bank_b": (47, 2.6, 0.75, 0.9, 13, 0.27, "bank"),
    # Seen from a little above: the broken deck between the towers.
    "deck_a": (53, 2.0, 0.72, 1.2, 13, 0.27, "deck"),
    "deck_b": (67, 1.7, 0.70, 1.1, 9, 0.28, "deck"),
    "deck_c": (71, 2.2, 0.55, 1.2, 15, 0.22, "deck"),
    "deck_d": (83, 1.4, 0.70, 1.0, 6, 0.30, "deck"),
    "puff_a": (97, 1.1, 0.66, 0.8, 4, 0.27, "puff"),
    "puff_b": (101, 1.2, 0.52, 0.8, 5, 0.21, "puff"),
}
RES = 190  # voxels per cloud unit


@njit(cache=True)
def h3(x, y, z, s):
    h = (x * 374761393 + y * 668265263 + z * 2147483647 + s * 1274126177) & 0xFFFFFFFF
    h = ((h ^ (h >> 13)) * 1274126177) & 0xFFFFFFFF
    h = ((h ^ (h >> 16)) * 2246822519) & 0xFFFFFFFF
    return ((h ^ (h >> 13)) & 0xFFFFFF) / 16777216.0


@njit(cache=True)
def vnoise(x, y, z, s):
    ix, iy, iz = int(np.floor(x)), int(np.floor(y)), int(np.floor(z))
    fx, fy, fz = x - ix, y - iy, z - iz
    fx = fx * fx * fx * (fx * (fx * 6 - 15) + 10)
    fy = fy * fy * fy * (fy * (fy * 6 - 15) + 10)
    fz = fz * fz * fz * (fz * (fz * 6 - 15) + 10)
    r = 0.0
    for dz in range(2):
        for dy in range(2):
            for dx in range(2):
                w = (fx if dx else 1 - fx) * (fy if dy else 1 - fy) * (fz if dz else 1 - fz)
                r += w * h3(ix + dx, iy + dy, iz + dz, s)
    return r


@njit(cache=True)
def worley(x, y, z, s):
    ix, iy, iz = int(np.floor(x)), int(np.floor(y)), int(np.floor(z))
    best = 9.0
    for dz in range(-1, 2):
        for dy in range(-1, 2):
            for dx in range(-1, 2):
                cx, cy, cz = ix + dx, iy + dy, iz + dz
                px = cx + h3(cx, cy, cz, s) - x
                py = cy + h3(cx, cy, cz, s + 1) - y
                pz = cz + h3(cx, cy, cz, s + 2) - z
                d = px * px + py * py + pz * pz
                if d < best:
                    best = d
    return np.sqrt(best)


def spheres(seed, width, height, depth, count, size, kind):
    rng = np.random.default_rng(seed)
    out = []
    span = width * 0.5 - size * 1.05
    zspan = max(depth * 0.5 - size * 1.1, 0.0)
    for i in range(count):
        t = (i + 0.5) / count * 2 - 1 + rng.uniform(-0.6, 0.6) / count
        envelope = np.sqrt(max(0.0, 1 - 0.80 * t * t))
        r = size * (0.62 + 0.5 * rng.random()) * (0.55 + 0.5 * envelope)
        x = t * span
        z = rng.uniform(-1, 1) * zspan
        y = r * rng.uniform(0.35, 0.65)
        out.append((x, y, z, r))
        if kind == "tower":
            # Heaps climb on each other in the middle.
            top = y
            layers = 1 + int(rng.random() * 3.4 * envelope * envelope)
            for _ in range(layers):
                r2 = r * rng.uniform(0.62, 0.92)
                top += r * rng.uniform(0.55, 0.85)
                if top + r2 * 1.25 > height:
                    break
                out.append((x + rng.uniform(-0.35, 0.35) * r, top, z + rng.uniform(-0.3, 0.3) * r, r2))
                r = r2
        elif rng.random() < (0.7 if kind != "deck" else 0.45) * envelope:
            r2 = r * rng.uniform(0.6, 0.85)
            top = y + r * rng.uniform(0.5, 0.8)
            if top + r2 * 1.25 < height:
                out.append((x + rng.uniform(-0.4, 0.4) * r, top, z + rng.uniform(-0.3, 0.3) * r, r2))
    level = out
    for (n, lo, hi) in ((15, 0.36, 0.58), (13, 0.30, 0.50)):
        buds = []
        for (x, y, z, r) in level:
            for _ in range(n):
                d = rng.normal(size=3)
                d[1] = d[1] * 0.9 + 0.35
                d /= np.linalg.norm(d)
                if y + d[1] * r < 0.02:
                    continue
                r2 = r * rng.uniform(lo, hi)
                p = np.array([x, y, z]) + d * (r - r2 * 0.32)
                if p[1] + r2 * 1.15 > height or abs(p[0]) + r2 * 1.1 > width / 2 or abs(p[2]) + r2 * 1.1 > depth / 2:
                    continue
                buds.append((p[0], p[1], p[2], r2))
        out = out + buds
        level = buds
    return np.array(out, dtype=np.float64)


@njit(cache=True, parallel=True)
def sdf_grid(sp, nx, ny, nz, x0, y0, z0, cell, reach):
    g = np.full((nx, ny, nz), reach, dtype=np.float32)
    n = sp.shape[0]
    for i in prange(nx):
        px = x0 + (i + 0.5) * cell
        for s in range(n):
            sx, sy, sz, r = sp[s]
            R = r + reach
            dx = px - sx
            if abs(dx) > R:
                continue
            j0 = max(0, int((sy - R - y0) / cell))
            j1 = min(ny, int((sy + R - y0) / cell) + 1)
            k0 = max(0, int((sz - R - z0) / cell))
            k1 = min(nz, int((sz + R - z0) / cell) + 1)
            for j in range(j0, j1):
                dy = y0 + (j + 0.5) * cell - sy
                a = dx * dx + dy * dy
                if a > R * R:
                    continue
                for k in range(k0, k1):
                    dz = z0 + (k + 0.5) * cell - sz
                    d2 = a + dz * dz
                    if d2 < R * R:
                        d = np.sqrt(d2) - r
                        if d < g[i, j, k]:
                            g[i, j, k] = d
    return g


@njit(cache=True, parallel=True)
def density_grid(g, x0, y0, z0, cell, seed, height):
    nx, ny, nz = g.shape
    out = np.zeros_like(g)
    for i in prange(nx):
        x = x0 + (i + 0.5) * cell
        for j in range(ny):
            y = y0 + (j + 0.5) * cell
            for k in range(nz):
                d = g[i, j, k]
                if d > 0.09:
                    continue
                z = z0 + (k + 0.5) * cell
                # Slow warp, so that the spheres do not show as spheres.
                wx = vnoise(x * 5.1, y * 5.1, z * 5.1, seed + 5) - 0.5
                wy = vnoise(x * 5.1 + 7.3, y * 5.1, z * 5.1, seed + 6) - 0.5
                wz = vnoise(x * 5.1, y * 5.1 + 3.1, z * 5.1, seed + 7) - 0.5
                X, Y, Z = x + wx * 0.07, y + wy * 0.07, z + wz * 0.07
                b = 0.0
                amp, f, tot = 1.0, 8.5, 0.0
                for o in range(5):
                    b += amp * (1.0 - min(worley(X * f, Y * f, Z * f, seed + 20 + o * 3), 1.0))
                    tot += amp
                    amp *= 0.55
                    f *= 2.05
                b = b / tot - 0.45
                fb = 0.0
                amp, f = 0.5, 9.0
                for o in range(5):
                    fb += amp * (vnoise(X * f, Y * f, Z * f, seed + 60 + o) - 0.5)
                    amp *= 0.5
                    f *= 2.1
                # Crisp billows on top, frayed towards the flat base.
                low = 1.0 - min(max((y / height) / 0.35, 0.0), 1.0)
                e = -d + 0.135 * b + (0.05 + 0.12 * low) * fb - 0.010
                soft = 0.010 + 0.035 * low
                q = min(max(e / soft, 0.0), 1.0)
                q = q * q * (3 - 2 * q)
                base = y + (vnoise(x * 6.0, 0.0, z * 6.0, seed + 90) - 0.5) * 0.10 - 0.035
                q *= min(max(base / 0.07, 0.0), 1.0)
                # A thin veil around the frayed parts.
                v = min(max((e + 0.05) / 0.05, 0.0), 1.0) * min(max((fb + 0.02) * 6.0, 0.0), 1.0)
                q = max(q, 0.035 * v * min(max(base / 0.05, 0.0), 1.0))
                out[i, j, k] = q
    return out


def main():
    out_dir = sys.argv[1]
    names = sys.argv[2:] or list(CLOUDS)
    for name in names:
        seed, w, h, d, count, size, kind = CLOUDS[name]
        sp = spheres(seed, w, h, d, count, size, kind)
        cell = 1.0 / RES
        nx, ny, nz = (int(np.ceil(v * RES)) for v in (w, h, d))
        g = sdf_grid(sp, nx, ny, nz, -w / 2, 0.0, -d / 2, cell, 0.10)
        rho = density_grid(g, -w / 2, 0.0, -d / 2, cell, seed, h)
        # Fade the last cells: a cut face would show.
        for axis, n in enumerate((nx, ny, nz)):
            ramp = np.clip(np.minimum(np.arange(n), np.arange(n)[::-1]) / 6.0, 0, 1)
            shape = [1, 1, 1]
            shape[axis] = n
            if axis == 1:
                ramp = np.clip(np.arange(n)[::-1] / 6.0, 0, 1)
            rho *= ramp.reshape(shape).astype(np.float32)
        np.save(f"{out_dir}/{name}.npy", rho.astype(np.float32))
        with open(f"{out_dir}/{name}.txt", "w") as f:
            f.write(f"{w} {h} {d} {RES} {kind}\n")
        print(name, sp.shape[0], "spheres", rho.shape, "filled", float((rho > 0.5).mean()), flush=True)


main()
