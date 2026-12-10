"""Makes the Mac icon (Apple's grid) from the full-bleed 1024 px tile.

The 1024 canvas holds an 824 px squircle at 100 px from each edge with a soft shadow,
as macOS 11+ expects; macOS 26 shows icons of another shape shrunk in a gray frame.
Usage: python mac_icon.py <tile-1024.png> <out-dir>  (writes the .iconset PNGs)
"""
import sys, os
from PIL import Image, ImageDraw, ImageFilter

src, out = sys.argv[1], sys.argv[2]
SS = 4  # supersampling for the mask edge
BODY, MARGIN, CANVAS = 824, 100, 1024

tile = Image.open(src).convert("RGBA")
# Enlarge a little so the squircle's corners fall inside the tile's rounded corners.
big = int(1024 * 1.05)
tile = tile.resize((big, big), Image.LANCZOS)
o = (big - 1024) // 2
tile = tile.crop((o, o, o + 1024, o + 1024))

def squircle(size, n=5.0):
    s = size * SS
    a = s / 2
    pts = []
    import math
    for i in range(2000):
        t = 2 * math.pi * i / 2000
        c, si = math.cos(t), math.sin(t)
        x = a + a * (abs(c) ** (2 / n)) * (1 if c >= 0 else -1)
        y = a + a * (abs(si) ** (2 / n)) * (1 if si >= 0 else -1)
        pts.append((x, y))
    m = Image.new("L", (s, s), 0)
    ImageDraw.Draw(m).polygon(pts, fill=255)
    return m.resize((size, size), Image.LANCZOS)

mask = squircle(1024)
tile.putalpha(Image.composite(tile.getchannel("A"), Image.new("L", (1024, 1024), 0), mask))
body = tile.resize((BODY, BODY), Image.LANCZOS)

canvas = Image.new("RGBA", (CANVAS, CANVAS), (0, 0, 0, 0))
shadow = Image.new("L", (CANVAS, CANVAS), 0)
shadow.paste(body.getchannel("A"), (MARGIN, MARGIN + 10))
shadow = shadow.filter(ImageFilter.GaussianBlur(14)).point(lambda v: int(v * 0.30))
canvas.paste(Image.new("RGBA", (CANVAS, CANVAS), (0, 0, 0, 255)), (0, 0), shadow)
canvas.alpha_composite(body, (MARGIN, MARGIN))

os.makedirs(out, exist_ok=True)
canvas.save(os.path.join(out, "preview-1024.png"))
iconset = os.path.join(out, "mae.iconset")
os.makedirs(iconset, exist_ok=True)
for pt in (16, 32, 128, 256, 512):
    for scale in (1, 2):
        px = pt * scale
        name = f"icon_{pt}x{pt}{'@2x' if scale == 2 else ''}.png"
        canvas.resize((px, px), Image.LANCZOS).save(os.path.join(iconset, name))
print("ok")
