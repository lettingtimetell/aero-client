"""Packs the lit clouds of sky_train_cloud_render.py into one picture for the Sky Train scene.

    python sky_train_cloud_pack.py IN_DIR OUT_DIR PIXELS_PER_UNIT

Writes OUT_DIR/clouds.png (red = sun light, green = sky light, blue = 0, alpha = coverage; the light
is multiplied by the coverage and stored with the sRGB curve) and OUT_DIR/clouds.txt (name, x, y, width,
height in pixels, width and height in cloud units; the foot of the cloud is the lower edge).
"""
import sys

import numpy as np
from PIL import Image

NAMES = ["tower_a", "tower_b", "bank_a", "bank_b", "deck_a", "deck_b", "deck_c", "deck_d", "puff_a", "puff_b"]
RENDER_WIDTH = 2.6  # cloud units across the width the renderer was given
SIDE, BACK = 0.55, 0.65  # how much of each sun
SHEET = 1280


def srgb(v):
    v = np.clip(v, 0, 1)
    return np.where(v <= 0.0031308, v * 12.92, 1.055 * v ** (1 / 2.4) - 0.055)


def resize(a, w, h):
    return np.stack([np.asarray(Image.fromarray(a[..., k]).resize((w, h), Image.LANCZOS)) for k in range(a.shape[2])], -1)


def main():
    folder, out, density = sys.argv[1], sys.argv[2], float(sys.argv[3])
    rng = np.random.default_rng(1)
    sprites = []
    for name in NAMES:
        lit = np.load(f"{folder}/{name}-lit.npy")[::-1]
        w_units = float(open(f"{folder}/{name}.txt").read().split()[0])
        scale = lit.shape[1] / w_units
        a = lit[..., 3]
        rows, cols = np.where(a.max(1) > 0.012)[0], np.where(a.max(0) > 0.012)[0]
        lit = lit[rows[0]:rows[-1] + 1, cols[0]:cols[-1] + 1]
        light = np.stack([lit[..., 0] * SIDE + lit[..., 1] * BACK, lit[..., 2], lit[..., 3]], -1).astype(np.float32)
        units = (light.shape[1] / scale, light.shape[0] / scale)
        w, h = int(units[0] * density), int(units[1] * density)
        light = np.clip(resize(light, w, h), 0, 1)
        # Nothing may touch the sprite's edge.
        edge = np.minimum(np.minimum(np.arange(w), np.arange(w)[::-1])[None, :], np.minimum(np.arange(h), np.arange(h)[::-1])[:, None])
        light *= np.clip(edge / 5.0, 0, 1)[..., None]
        sprites.append((name, light, units))
    x = y = row = 2
    row = 0
    places = []
    for name, light, units in sorted(sprites, key=lambda s: -s[1].shape[0]):
        h, w = light.shape[:2]
        if x + w + 2 > SHEET:
            x, y, row = 2, y + row + 4, 0
        places.append((name, light, units, x, y))
        x, row = x + w + 4, max(row, h)
    height = (y + row + 2 + 15) // 16 * 16
    sheet = np.zeros((height, SHEET, 4), np.float32)
    lines = []
    for name, light, units, x, y in places:
        h, w = light.shape[:2]
        sheet[y:y + h, x:x + w, 0] = srgb(light[..., 0])
        sheet[y:y + h, x:x + w, 1] = srgb(light[..., 1])
        sheet[y:y + h, x:x + w, 3] = light[..., 2]
        lines.append(f"{name} {x} {y} {w} {h} {units[0]:.4f} {units[1]:.4f}")
    # Six bits are enough under the scene's grain, and the picture packs much smaller.
    levels = 127.0
    noise = rng.random(sheet.shape) - 0.5
    q = np.round(sheet * levels + noise * 0.0) / levels
    Image.fromarray((q * 255 + 0.5).astype(np.uint8), "RGBA").save(f"{out}/clouds.png", optimize=True)
    lines.sort(key=lambda l: NAMES.index(l.split()[0]))
    open(f"{out}/clouds.txt", "w", newline="\n").write("\n".join(lines) + "\n")
    print("\n".join(lines), SHEET, height)


main()
