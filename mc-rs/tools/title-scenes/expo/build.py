"""Build the Expo Hall's scene file (`crates/mc-render/src/loading_scene/expo/expo.bin`).

    python build.py --textures <folder with the 1.8.9 jar's assets/minecraft/textures> [--out FILE]
                    [--rays 512] [--passes 3] [--cache FOLDER]

Needs numpy, scipy, numba and Pillow. The textures are read for their average colours only (light
that bounces off a block takes its colour along); none of their pixels end up in the file.
"""
import argparse
import re
import struct
import time
from pathlib import Path

import numpy as np

import cloth
import hall
import sails
from blocks import BLEND, CUTOUT, EMIT, FLOOR, SCREEN, SOLID, WINDOW, Layers
from light import CH, Tracer
from pack import File, pack_mesh, png

HERE = Path(__file__).resolve().parent
RUST = HERE.parents[2] / "crates/mc-render/src/loading_scene/expo.rs"
PARAMS = 128


def paths():
    text = RUST.read_text(encoding="utf-8")
    block = text[text.index("pub const JAR_TEXTURES"):]
    return re.findall(r'"(textures/[^"]+\.png)"', block[:block.index("];")])


# ---- the camera: base, what it looks at, how far and how slowly both sway
EYE, FOV = (-3.2, 2.6, 4.0), 52.0
TARGET, ASPECT = (0.6, 6.7, -20.0), 1.62


def behind_logo(p, margin=60.0):
    """Whether something small at `p` can show behind the menu's logo, on frames from 4:3 to 21:9."""
    eye = np.array(EYE)
    f = np.array(TARGET) - eye
    f /= np.linalg.norm(f)
    r = np.cross(f, (0.0, 1.0, 0.0))
    r /= np.linalg.norm(r)
    v = np.asarray(p, float) - eye
    if v @ f < 0.5:
        return False
    for aspect in (4 / 3, 16 / 10, 16 / 9, 21 / 9):
        k = 540 / (np.tan(np.radians(FOV / 2)) * min(max(ASPECT / aspect, 1), 1.5))
        x, y = 540 * aspect + v @ r / (v @ f) * k, 540 - v @ np.cross(r, f) / (v @ f) * k
        if 100 - margin < x < 710 + margin and 90 - margin < y < 182 + margin:
            return True
    return False


def eyes():
    """Corners of the space the eye moves in, and the same under the floor (the mirror's eye)."""
    e = np.array(EYE)
    sway = np.array([1.4, 0.5, 0.8])
    pts = [e + sway * (a, b, c) for a in (-1, 1) for b in (-1, 1) for c in (-1, 1)]
    return np.array(pts + [p * (1, -1, 1) for p in pts])


def facing(q, pts):
    if q.obj:
        return True
    if q.p[:, 1].min() < -0.01:
        return False  # under the floor: it would cover the mirror image
    if q.kind != SOLID:
        return True
    return bool((((pts[:, None] - q.p[None]) @ q.n) > 1e-6).any())


def density(q):
    d = np.linalg.norm(q.p.mean(0) - EYE)
    near = np.linalg.norm(q.p - EYE, axis=1).min()
    d = min(d, near + 6)
    return 4 if d < 17 else 3 if d < 27 else 2 if d < 45 else 1


def charts(quads):
    """A size in texels for every quad (texels sit on its edges), then a place in the atlas."""
    for q in quads:
        if q.mat in (WINDOW, SCREEN, EMIT) or not q.bake:
            q.size = (1, 1)
            continue
        w, h = np.linalg.norm(q.p[1] - q.p[0]), np.linalg.norm(q.p[3] - q.p[0])
        k = density(q)
        q.size = tuple(int(np.clip(np.ceil(s * k - 1e-6), 1, 96)) + 1 for s in (w, h))
    order = sorted(range(len(quads)), key=lambda i: (-quads[i].size[1], -quads[i].size[0]))
    width = 1024
    # shelves
    x = y = shelf = 0
    for i in order:
        w, h = quads[i].size
        if x + w > width:
            x, y, shelf = 0, y + shelf, 0
        shelf = max(shelf, h)
        quads[i].chart = (x, y, w, h)
        x += w
    return width, y + shelf


def texels(quads, lo):
    """Every texel's place, normal and half extents, and the block face it belongs to."""
    P, N, T, C, F, S = [], [], [], [], [], []
    names = [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)]
    for q in quads:
        x, y, w, h = q.chart
        if (w, h) == (1, 1):
            continue
        # texel (0, 0) is the quad's top left corner: p[3]; right: p[2]; down: p[0]
        o, eu, ev = q.p[3], q.p[2] - q.p[3], q.p[0] - q.p[3]
        lu, lv = np.linalg.norm(eu), np.linalg.norm(ev)
        iu, iv = min(0.06, lu * 0.2) / lu, min(0.06, lv * 0.2) / lv
        u = np.clip(np.arange(w) / (w - 1), iu, 1 - iu)
        v = np.clip(np.arange(h) / (h - 1), iv, 1 - iv)
        uu, vv = np.meshgrid(u, v)
        p = o + uu[..., None] * eu + vv[..., None] * ev
        P.append(p.reshape(-1, 3))
        N.append(np.broadcast_to(q.n, (w * h, 3)))
        # texels on an edge look only so far inward that they never leave the quad
        ku = np.minimum(np.minimum(uu, 1 - uu), 0.5 / (w - 1))[..., None] * eu
        kv = np.minimum(np.minimum(vv, 1 - vv), 0.5 / (h - 1))[..., None] * ev
        T.append(np.concatenate([ku, kv], -1).reshape(-1, 6))
        C.append(np.floor(p.reshape(-1, 3) - q.n * 0.05).astype(int) - lo)
        f = int(np.argmax([np.dot(q.n, m) for m in names]))
        F.append(np.full(w * h, f))
        yy, xx = np.meshgrid(np.arange(h) + y, np.arange(w) + x, indexing="ij")
        S.append(np.stack([yy.ravel(), xx.ravel()], -1))
    cat = np.concatenate
    return cat(P), cat(N), cat(T), cat(C), cat(F), cat(S)


def smooth(img, valid, quads):
    """Fill texels that had no free point, then a light blur that stays inside every chart."""
    out = img.copy()
    for q in quads:
        x, y, w, h = q.chart
        if w * h < 4:
            continue
        a = img[y:y + h, x:x + w].copy()
        ok = valid[y:y + h, x:x + w].astype(float)
        for _ in range(24):
            if ok.min() > 0 or ok.max() == 0:
                break
            p = np.pad(a * ok[..., None], ((1, 1), (1, 1), (0, 0)))
            m = np.pad(ok, 1)
            s = p[:-2, 1:-1] + p[2:, 1:-1] + p[1:-1, :-2] + p[1:-1, 2:]
            c = m[:-2, 1:-1] + m[2:, 1:-1] + m[1:-1, :-2] + m[1:-1, 2:]
            fill = (ok == 0) & (c > 0)
            a[fill] = s[fill] / c[fill][:, None]
            ok[fill] = 1
        for axis in (0, 1):
            if a.shape[axis] >= 3:
                p = np.pad(a, [(1, 1) if i == axis else (0, 0) for i in range(3)], mode="edge")
                b = np.moveaxis(p, axis, 0)
                a = np.moveaxis(b[:-2] * 0.22 + b[1:-1] * 0.56 + b[2:] * 0.22, 0, axis)
        out[y:y + h, x:x + w] = a
    return out


def points_on(shape_light, place, scale, channel, count):
    """A sail as shining points for the hall: `place` turns shape space into the world."""
    p, n, front, back, area = shape_light
    p, n = place(p), place(n) - place(np.zeros(3))
    rad = np.zeros((len(p), 2, 4))
    rad[:, 0, channel] = front[:, 0] + front[:, 2] * 0.8 + front[:, 3]
    rad[:, 1, channel] = back[:, 0] + back[:, 2] * 0.8 + back[:, 3]
    rad[:, 0, channel + 1], rad[:, 1, channel + 1] = front[:, 1], back[:, 1]
    power = rad.sum((1, 2)) * area + 1e-9
    rng = np.random.default_rng(4)
    cdf = np.cumsum(power) / power.sum()
    pick = np.searchsorted(cdf, (np.arange(count) + rng.random(count)) / count)
    prob = power / power.sum()
    return p[pick], n[pick], rad[pick], area[pick] / (prob[pick] * count), power.sum()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--textures", required=True)
    ap.add_argument("--out", default=str(RUST.parent / "expo/expo.bin"))
    ap.add_argument("--rays", type=int, default=512)
    ap.add_argument("--passes", type=int, default=3)
    ap.add_argument("--cache", default=None, help="folder for the simulated cloth")
    args = ap.parse_args()
    t0 = time.time()
    say = lambda *a: print(f"[{time.time() - t0:5.1f}]", *a, flush=True)

    L = Layers(paths(), args.textures)
    h = hall.build(L, behind_logo, sails.cloud())
    steel = sails.hang(h, L)
    h.mesh_blocks()
    pts = eyes()
    quads = [q for q in h.quads if facing(q, pts)]
    quads.sort(key=lambda q: (q.kind, np.linalg.norm(q.p.mean(0) - EYE) * (-1 if q.kind == BLEND else 1)))
    size = charts(quads)
    say(len(h.quads), "quads,", len(quads), "kept, lightmap", size)

    # ---- the sails
    shapes = sails.shapes()
    lit = []
    for shape in shapes:
        cache = Path(args.cache) / f"{shape.name}-{shape.key()}.npy" if args.cache else None
        if cache and cache.is_file():
            shape.x = np.load(cache)
        else:
            shape.simulate()
            if cache:
                np.save(cache, shape.x)
        lit.append(sails.shine(shape))
    say("sails simulated and lit")

    tracer = Tracer(h, L)
    clouds = []
    for name, place, channel, count in sails.instances():
        i = [s.name for s in shapes].index(name)
        clouds.append(points_on(lit[i], place, 1.0, channel, count))
    pos, nrm, rad, area, _ = [np.concatenate(c) if np.ndim(c[0]) else sum(c) for c in zip(*clouds)]
    tracer.set_sails(pos, nrm, rad, area)

    P, N, T, C, F, S = texels(quads, h.lo)
    say(len(P), "texels to light")
    for i in range(args.passes):
        rays = args.rays if i == args.passes - 1 else max(24, args.rays // 6)
        e = tracer.gather(np.concatenate([P, N], 1), T, rays, seed=1 + i * 1000003)
        if i < args.passes - 1:
            tracer.refresh(e, C, F)
        say("pass", i, "mean", np.round(np.maximum(e, 0).mean(0), 4))
    img = np.zeros((size[1], size[0], CH), np.float32)
    ok = np.zeros((size[1], size[0]), bool)
    img[S[:, 0], S[:, 1]] = np.maximum(e, 0)
    ok[S[:, 0], S[:, 1]] = e[:, 0] >= 0
    img = smooth(img, ok, quads)
    # square root, each channel to its own brightest (but for the last thousandth)
    top = np.array([max(np.quantile(img[ok][:, c], 0.9995), 1e-6) for c in range(CH)])
    enc = np.clip(np.sqrt(np.clip(img / top, 0, 1)) * 255 + 0.5, 0, 255).astype(np.uint8)
    lmap = np.concatenate([enc[..., :4], enc[..., 4:]], 0)

    # ---- the sails' maps
    f = File()
    maps, scales = [], []
    for shape, (p, n, front, back, _) in zip(shapes, lit):
        house = tracer.gather(np.concatenate([p, n], 1).astype(np.float64) + 0.0, np.zeros((len(p), 6)), 96, 77)
        lamps = house[:, 4:7] @ (0.3, 0.5, 0.2) + house[:, 7] + house[:, 0] * 0.6 + house[:, 1] * 0.4
        front = front.copy()
        front[:, 3] = np.maximum(lamps, 0) * 0.5 / np.pi
        scale = np.maximum(np.quantile(front, 0.9995, axis=0), 1e-6)
        scales.append(scale)
        g = np.clip(np.sqrt(np.clip(front / scale, 0, 1)) * 255 + 0.5, 0, 255).astype(np.uint8)
        maps.append(g.reshape(cloth.MW, cloth.MH, 4).transpose(1, 0, 2)[::-1])
        maps.append(sails.relief(shape))
    say("sails' maps done")

    # only the layers something shows
    inlay = L("quartz_block_top")  # the checkered floor's second texture
    shown = sorted({q.layer for q in quads} | {inlay})
    for q in quads:
        q.layer = shown.index(q.layer)
    unread = set(L.paths) - {L.paths[L.specs[i][0]] for i in shown}
    if unread:
        say("listed in expo.rs but not shown:", *sorted(unread))
    params = sails.params(EYE, FOV, TARGET, ASPECT, top, scales, shown.index(inlay))
    f.add("PARM", np.asarray(params, "<f4").reshape(PARAMS, 4).tobytes())
    f.add("LAYR", b"".join(struct.pack("<8H", *map(int, s)) for s in (L.specs[i] for i in shown)))
    kinds = np.array([q.kind for q in quads])
    draws = []
    for kind in (SOLID, CUTOUT, BLEND):
        at = np.flatnonzero(kinds == kind)
        if len(at):
            # the floor mirrors: it is not in its own mirror image
            draws.append((kind, int(at[0]), len(at), 3))
    draws.insert(1, (3, 0, len(sails.instances()), 3))
    f.add("DRAW", b"".join(struct.pack("<4I", *d) for d in draws))
    f.add("MESH", pack_mesh(quads, (lmap.shape[1], size[1])))
    f.add("LMAP", png(lmap))
    for i, shape in enumerate(shapes):
        grid = np.round(shape.x[::2, ::2] * 512).astype(np.int32)
        assert np.abs(grid).max() < 32768
        raw = grid.astype(">i2").view(np.uint8).reshape(*grid.shape[:2], 3, 2).transpose(1, 0, 2, 3)
        rgba = np.zeros((raw.shape[0] * 2, raw.shape[1], 4), np.uint8)
        rgba[:raw.shape[0], :, :3], rgba[raw.shape[0]:, :, :3] = raw[..., 0], raw[..., 1]
        rgba[..., 3] = 0
        f.add("SPOS", png(rgba))
        f.add("SMAP", png(maps[2 * i]))
        f.add("SMAP", png(maps[2 * i + 1]))
    total = f.write(args.out)
    say("wrote", args.out, total, "bytes", f.sizes)


if __name__ == "__main__":
    main()
