"""Bakes the light of the Sky Train scene's cabin: how sky light and the sun's patches spread in it.

    python sky_train_cabin_light.py SCENE_DIR [RAYS] [--view OUT.png JAR_TEXTURE_DIR [WIDTHxHEIGHT]]

Reads SCENE_DIR/scene.txt and writes SCENE_DIR/cabin.png: for every texel of every box face, as laid
out in `sky_train/cabin.rs`: red = light of the sky through the windows (with its bounces), green =
light of the sun bouncing in the cabin, blue = whether the cabin's own boxes let the sun through,
alpha = 255. Red and green are stored as square roots of half the value. `--view` draws the cabin
with that light instead, for composing it.
"""
import math
import sys

import numpy as np
from numba import njit, prange
from PIL import Image

LIGHT_WIDTH, FREE_LIGHT = 512, 4
PLANES = [(0, 2, 1), (0, 2, 1), (1, 0, 2), (1, 0, 2), (2, 0, 1), (2, 0, 1)]
ALBEDO = {"quartz": 0.80, "snow": 0.84, "wool_colored_white": 0.72, "wool_colored_light_blue": 0.34, "wool_colored_silver": 0.45,
          "wool_colored_gray": 0.16, "wool_colored_black": 0.05, "iron": 0.6, "sea": 0.8, "planks_birch": 0.55, "wool_colored_cyan": 0.18,
          "stone_diorite": 0.55, "hardened_clay_stained_white": 0.5, "wool_colored_blue": 0.12}


def read(folder):
    boxes, values = [], {}
    for line in open(f"{folder}/scene.txt", encoding="utf-8"):
        w = line.split("#")[0].split()
        if not w:
            continue
        if w[0] in ("box", "shade"):
            a = [float(v) for v in w[1:7]]
            opt = dict(o.split("=") for o in w[8 if w[0] == "box" else 7:] if "=" in o)
            hidden = 0
            for c in opt.get("hide", ""):
                hidden |= 1 << ("wedunsWEDUNS".index(c) % 6)
            boxes.append(dict(min=a[:3], max=a[3:], tex=w[7] if w[0] == "box" else "", hidden=hidden,
                              shade=w[0] == "shade", finish=opt.get("finish", "plain"), bone=int(float(opt.get("bone", 0)))))
        elif w[0] == "set":
            values[w[1]] = [float(v) for v in w[2:]]
    return boxes, values


def albedo(tex):
    side = (tex.split("/") + tex.split("/"))[1].split("*")[0] if tex else ""
    for key in sorted(ALBEDO, key=len, reverse=True):
        if side.startswith(key):
            return ALBEDO[key]
    return 0.5


@njit(cache=True, fastmath=True)
def hit(lo, hi, n, ox, oy, oz, dx, dy, dz, tmax):
    """Nearest box and the axis of the face that is hit."""
    best, which, axis = tmax, -1, 0
    ix, iy, iz = 1.0 / dx if dx else 1e30, 1.0 / dy if dy else 1e30, 1.0 / dz if dz else 1e30
    for i in range(n):
        ax, bx = (lo[i, 0] - ox) * ix, (hi[i, 0] - ox) * ix
        ay, by = (lo[i, 1] - oy) * iy, (hi[i, 1] - oy) * iy
        az, bz = (lo[i, 2] - oz) * iz, (hi[i, 2] - oz) * iz
        nx, fx = min(ax, bx), max(ax, bx)
        ny, fy = min(ay, by), max(ay, by)
        nz, fz = min(az, bz), max(az, bz)
        near, far = max(nx, ny, nz), min(fx, fy, fz)
        if near < far and near > 1e-3 and near < best:
            best, which = near, i
            axis = 0 if near == nx else (1 if near == ny else 2)
    return best, which, axis


@njit(cache=True, fastmath=True)
def sunlit(lo, hi, n, x, y, z, sun, win):
    """Whether the sun gets here through one of the windows."""
    if z < 0:
        return 0.0
    t = -z / sun[2]
    px, py = x + sun[0] * t, y + sun[1] * t
    ok = False
    for w in range(win.shape[0]):
        if win[w, 0] < px < win[w, 2] and win[w, 1] < py < win[w, 3]:
            ok = True
    if not ok:
        return 0.0
    _, i, _ = hit(lo, hi, n, x, y, z, sun[0], sun[1], sun[2], t)
    return 1.0 if i < 0 else 0.0


@njit(cache=True, fastmath=True)
def sky(dx, dy, dz):
    """The land outside: bright sky, haze at the horizon, the bay below."""
    if dy > 0:
        return 0.75 + 0.45 * math.exp(-dy * 3.0)
    return 0.42 + 0.35 * math.exp(dy * 5.0)


@njit(cache=True, fastmath=True)
def gather(lo, hi, alb, lamp, n, x, y, z, nx, ny, nz, rays, bounces, sun, win, seed):
    """Sky light and bounced sun light that arrive at a point (cosine weighted)."""
    np.random.seed(seed)
    if abs(ny) < 0.9:
        tx, ty, tz = nz, 0.0, -nx
    else:
        tx, ty, tz = 1.0, 0.0, 0.0
    ln = math.sqrt(tx * tx + ty * ty + tz * tz)
    tx, ty, tz = tx / ln, ty / ln, tz / ln
    bx, by, bz = ny * tz - nz * ty, nz * tx - nx * tz, nx * ty - ny * tx
    s_sky, s_sun = 0.0, 0.0
    k = int(math.sqrt(rays))
    for i in range(k * k):
        u, v = (i % k + np.random.random()) / k, (i // k + np.random.random()) / k
        r, a = math.sqrt(u), 2 * math.pi * v
        c = math.sqrt(1 - u)
        dx = tx * r * math.cos(a) + bx * r * math.sin(a) + nx * c
        dy = ty * r * math.cos(a) + by * r * math.sin(a) + ny * c
        dz = tz * r * math.cos(a) + bz * r * math.sin(a) + nz * c
        px, py, pz, w = x, y, z, 1.0
        for b in range(bounces):
            t, which, axis = hit(lo, hi, n, px, py, pz, dx, dy, dz, 1e6)
            if which < 0:
                # Out through a window: only the side with the windows is open.
                if pz + dz * 200 < 0 or dz < 0:
                    s_sky += w * sky(dx, dy, dz)
                break
            if lamp[which] > 0:
                s_sky += w * lamp[which]
                break
            w *= alb[which]
            px, py, pz = px + dx * t, py + dy * t, pz + dz * t
            mx, my, mz = 0.0, 0.0, 0.0
            if axis == 0:
                mx = -1.0 if dx > 0 else 1.0
            elif axis == 1:
                my = -1.0 if dy > 0 else 1.0
            else:
                mz = -1.0 if dz > 0 else 1.0
            px, py, pz = px + mx * 0.01, py + my * 0.01, pz + mz * 0.01
            lit = mx * sun[0] + my * sun[1] + mz * sun[2]
            if lit > 0:
                s_sun += w * lit * sunlit(lo, hi, n, px, py, pz, sun, win)
            # The next direction, cosine weighted.
            u, v = np.random.random(), np.random.random()
            r, a, c = math.sqrt(u), 2 * math.pi * v, math.sqrt(1 - u)
            if axis == 0:
                dx, dy, dz = mx * c, r * math.cos(a), r * math.sin(a)
            elif axis == 1:
                dx, dy, dz = r * math.cos(a), my * c, r * math.sin(a)
            else:
                dx, dy, dz = r * math.cos(a), r * math.sin(a), mz * c
            if dx == 0: dx = 1e-9
            if dy == 0: dy = 1e-9
            if dz == 0: dz = 1e-9
    return s_sky / (k * k), s_sun / (k * k)


@njit(parallel=True, cache=True, fastmath=True)
def bake(points, normals, lo, hi, alb, lamp, n, rays, sun, win):
    out = np.zeros((points.shape[0], 3), np.float32)
    for i in prange(points.shape[0]):
        x, y, z = points[i]
        nx, ny, nz = normals[i]
        a, b = gather(lo, hi, alb, lamp, n, x, y, z, nx, ny, nz, rays, 7, sun, win, i)
        out[i, 0], out[i, 1] = a, b
        # The sun past the cabin's own boxes, the windows apart (the shader works those out).
        if nx * sun[0] + ny * sun[1] + nz * sun[2] > 0:
            free = 0.0
            for k in range(9):
                jx, jy = (k % 3 - 1) * 0.022, (k // 3 - 1) * 0.022
                t = -z / sun[2] if z > 0 else 0.0
                _, which, _ = hit(lo, hi, n, x, y, z, sun[0] + jx, sun[1] + jy, sun[2], t)
                free += 1.0 / 9 if which < 0 else 0.0
            out[i, 2] = free
    return out


def texels(length, grid):
    return int(min(max(math.ceil(length / grid - 1e-4) + 1, 2), 128))


def layout(boxes, grid):
    faces, x, y, row = [], FREE_LIGHT, 0, FREE_LIGHT
    for bi, b in enumerate(boxes):
        if b["shade"]:
            continue
        for face in range(6):
            if b["hidden"] & (1 << face):
                continue
            _, u, v = PLANES[face]
            w, h = texels(b["max"][u] - b["min"][u], grid), texels(b["max"][v] - b["min"][v], grid)
            if x + w > LIGHT_WIDTH:
                x, y, row = 0, y + row, 0
            faces.append((bi, face, x, y, w, h))
            x, row = x + w, max(row, h)
    return faces, y + row


def view_dir(yaw, pitch):
    yaw, pitch = math.radians(yaw), math.radians(pitch)
    f = np.array([-math.sin(yaw) * math.cos(pitch), math.sin(pitch), -math.cos(yaw) * math.cos(pitch)])
    r = np.array([math.cos(yaw), 0.0, -math.sin(yaw)])
    return f, r, np.cross(r, f)


@njit(parallel=True, cache=True, fastmath=True)
def look(W, H, e, f, r, u, tx, ty, lo, hi, alb, lamp, n, sun, win, rays, tex, texid, mean):
    out = np.zeros((H, W, 3), np.float32)
    for py in prange(H):
        for px in range(W):
            a, b = (2 * (px + 0.5) / W - 1) * tx, (1 - 2 * (py + 0.5) / H) * ty
            dx, dy, dz = f[0] + r[0] * a + u[0] * b, f[1] + r[1] * a + u[1] * b, f[2] + r[2] * a + u[2] * b
            ln = math.sqrt(dx * dx + dy * dy + dz * dz)
            dx, dy, dz = dx / ln, dy / ln, dz / ln
            t, which, axis = hit(lo, hi, n, e[0], e[1], e[2], dx, dy, dz, 1e6)
            if which < 0:
                g = max(dy, 0.0)
                if dy > 0:
                    out[py, px] = np.array([0.35 + 0.4 * math.exp(-g * 6), 0.62 + 0.25 * math.exp(-g * 6), 0.95], np.float32)
                else:
                    out[py, px] = np.array([0.15, 0.62, 0.66], np.float32)
                continue
            x, y, z = e[0] + dx * t, e[1] + dy * t, e[2] + dz * t
            nn = np.zeros(3)
            nn[axis] = -1.0 if (dx, dy, dz)[axis] > 0 else 1.0
            x, y, z = x + nn[0] * 0.01, y + nn[1] * 0.01, z + nn[2] * 0.01
            s, b2 = gather(lo, hi, alb, lamp, n, x, y, z, nn[0], nn[1], nn[2], rays, 5, sun, win, py * W + px)
            lit = max(nn[0] * sun[0] + nn[1] * sun[1] + nn[2] * sun[2], 0.0) * sunlit(lo, hi, n, x, y, z, sun, win)
            tu, tv = (z, -y) if axis == 0 else ((x, z) if axis == 1 else (x, -y))
            layer = texid[which, 0] if axis == 1 and nn[1] > 0 else (texid[which, 2] if axis == 1 else texid[which, 1])
            c = tex[layer, int(math.floor(tv)) % 16, int(math.floor(tu)) % 16]
            for k in range(3):
                L = s * (0.62, 0.80, 1.0)[k] * 1.0 + (b2 + lit) * (1.0, 0.93, 0.80)[k] * 2.6
                if lamp[which] > 0:
                    L = 1.3
                out[py, px, k] = c[k] * L
    return out


def main():
    folder = sys.argv[1]
    rays = int(sys.argv[2]) if len(sys.argv) > 2 and not sys.argv[2].startswith("--") else 1024
    boxes, values = read(folder)
    solid = [b for b in boxes if b["finish"] != "cut"]
    lo = np.array([b["min"] for b in solid], float)
    hi = np.array([b["max"] for b in solid], float)
    alb = np.array([albedo(b["tex"]) for b in solid], float)
    lamp = np.array([values.get("lamp", [1.2])[0] if b["finish"] == "lamp" else 0.0 for b in solid], float)
    n = len(solid)
    sun = np.array(values["cabin_sun"], float)
    sun /= np.linalg.norm(sun)
    main_window = [v * 16 for v in values["window"]]
    others = values.get("windows", [])
    win = np.array([main_window] + [[v * 16 for v in others[i:i + 4]] for i in range(0, len(others), 4)], float)
    if "--view" in sys.argv:
        at = sys.argv.index("--view")
        size = sys.argv[at + 3] if len(sys.argv) > at + 3 else "960x540"
        W, H = (int(v) for v in size.split("x"))
        names, layers = {}, []

        def layer(spec):
            if spec not in names:
                name, _, tint = spec.partition("*")
                im = np.asarray(Image.open(f"{sys.argv[at + 2]}/{name}.png").convert("RGBA").crop((0, 0, 16, 16)), float)[..., :3] / 255
                if tint:
                    im = im * np.array([int(tint[i:i + 2], 16) for i in (0, 2, 4)]) / 255
                names[spec] = len(layers)
                layers.append(im**2.2)
            return names[spec]

        ids = []
        for b in solid:
            p = (b["tex"] or "stone").split("/")
            ids.append([layer(p[0]), layer(p[1] if len(p) > 1 else p[0]), layer(p[2] if len(p) > 2 else p[0])])
        e = np.array(values["eye"]) * 16
        yaw, pitch, fov = values["view"]
        f, r, u = view_dir(yaw, pitch)
        wide = W / H / (16 / 9)
        s = math.tan(math.radians(fov) / 2)
        ty = min(s / wide, 1.3) if wide < 1 else s / wide**0.35
        img = look(W, H, e, f, r, u, ty * W / H, ty, lo, hi, alb, lamp, n, sun, win, max(rays // 8, 16), np.array(layers), np.array(ids), 0)
        img = 1 - np.exp(-img * 1.5)
        Image.fromarray((np.clip(img, 0, 1) ** (1 / 2.2) * 255).astype(np.uint8)).save(sys.argv[at + 1])
        return
    grid = values.get("light_grid", [2.0])[0]
    faces, height = layout(boxes, grid)
    points, normals, where = [], [], []
    for bi, face, x0, y0, w, h in faces:
        b = boxes[bi]
        axis, u, v = PLANES[face]
        front = face % 2 == 1
        nn = [0.0, 0.0, 0.0]
        nn[axis] = 1.0 if front else -1.0
        for j in range(h):
            for i in range(w):
                p = [0.0, 0.0, 0.0]
                p[axis] = (b["max"] if front else b["min"])[axis] + nn[axis] * 0.02
                # Just inside the face's edge: a point on the edge would sit in its neighbour.
                su, sv = b["max"][u] - b["min"][u], b["max"][v] - b["min"][v]
                p[u] = b["min"][u] + np.clip(su * i / (w - 1), min(0.12, su / 2), max(su - 0.12, su / 2))
                p[v] = b["min"][v] + np.clip(sv * j / (h - 1), min(0.12, sv / 2), max(sv - 0.12, sv / 2))
                points.append(p)
                normals.append(nn)
                where.append((x0 + i, y0 + j))
    # The mobs and plants get the light at the cat's place, averaged over all directions.
    free = values.get("free_light", [-32, 14, 12])
    for nn in ([1.0, 0, 0], [0, 1.0, 0], [0, 0, 1.0], [0, 0, -1.0]):
        points.append(free)
        normals.append(nn)
    light = bake(np.array(points, float), np.array(normals, float), lo, hi, alb, lamp, n, rays, sun, win)
    out = np.zeros((height, LIGHT_WIDTH, 4), np.uint8)
    out[..., 3] = 255
    enc = np.stack([np.sqrt(np.clip(light[:, 0] / 2, 0, 1)), np.sqrt(np.clip(light[:, 1] / 2, 0, 1)), light[:, 2]], -1)
    for (x, y), c in zip(where, enc):
        out[y, x, :3] = np.round(c * 255)
    out[:FREE_LIGHT, :FREE_LIGHT, :3] = np.round(np.append(enc[-4:, :2].mean(0), 1.0) * 255)
    Image.fromarray(out, "RGBA").save(f"{folder}/cabin.png", optimize=True)
    print(f"{len(boxes)} boxes, {len(points)} texels, picture {LIGHT_WIDTH}x{height}")


main()
