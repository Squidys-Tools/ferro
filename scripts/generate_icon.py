#!/usr/bin/env python3
"""Regenerate the ferro app icon: assets/ferro.svg, assets/ferro.ico and the top bar logo in ui/assets/logo/.

The icon is Spark Core in the line style: a hexagonal iron nut drawn in steel lines with a blue four-point spark
breaking out of it, on the dark Ferro tile.

Every size is drawn from the same geometry by `svg_source(size)`, which sets stroke widths in real pixels and drops
detail that would turn to mush (bevels below 40 px, the inner hexagon below 32 px; below 64 px the spark is filled
instead of outlined). The 256 px version is the master in assets/ferro.svg.

Needs Python 3.11+ with Pillow and resvg-py:  python -m pip install --user Pillow resvg-py==0.5.0
"""

import io
import math
import struct
from pathlib import Path

import resvg_py
from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
ASSETS = ROOT / "assets"
LOGO_DIR = ROOT / "ui" / "assets" / "logo"
ICO_SIZES = (16, 20, 24, 32, 40, 48, 64, 96, 256)
# The top bar draws the logo at 28 px x the display scale (100% to 300%); one PNG per common scale.
LOGO_SIZES = (28, 35, 42, 49, 56, 63, 70, 84)

TILE_TOP, TILE_BOTTOM = "#1c2332", "#0c0f15"
RIM = ("#4a5675", "#252d3f", "#141821")
STEEL = "#aeb9cb"
ACCENT = "#5580ff"
ACCENT_PALE = "#c9d7ff"
SPARK_INSIDE = "#141a25"

C = 128.0


def f(v):
    return f"{v:.2f}".rstrip("0").rstrip(".")


def pts(points):
    return "M" + "L".join(f"{f(x)} {f(y)}" for x, y in points) + "Z"


def hexagon(r):
    return [(C + r * math.cos(math.radians(-90 + 60 * k)), C + r * math.sin(math.radians(-90 + 60 * k))) for k in range(6)]


def star(top, side, waist):
    return [(C, C - top), (C + waist, C - waist), (C + side, C), (C + waist, C + waist),
            (C, C + top), (C - waist, C + waist), (C - side, C), (C - waist, C - waist)]


def snapped_radius(size, r, width_px):
    """Nudges the hexagon so its vertical sides land on whole pixels (odd-width lines on pixel centres)."""
    if size >= 64:
        return r
    unit = 256 / size
    half = (C / unit) % 1 + (.5 if round(width_px) % 2 else 0)  # where a line centre should sit, as a pixel fraction
    apothem_px = r * math.cos(math.radians(30)) / unit
    best = round(apothem_px - half) + half
    return best * unit / math.cos(math.radians(30))


def svg_source(size=256):
    unit = 256 / size  # icon units per output pixel
    nut_w = max(6.0, 1.25 * unit)
    spark_w = max(6.0, 1.4 * unit)
    rim_w = max(2.0, .9 * unit) if size < 256 else 2.0
    outer = hexagon(snapped_radius(size, 86, nut_w / unit))
    inner = hexagon(50)
    nut = pts(outer)
    if size >= 32:
        nut += pts(inner)
    if size >= 40:
        nut += "".join(f"M{f(a[0])} {f(a[1])}L{f(b[0])} {f(b[1])}" for a, b in zip(outer, inner))
    if size >= 64:
        spark_el = f'<path d="{pts(star(98, 88, 13))}" fill="{SPARK_INSIDE}" stroke="{ACCENT}" stroke-width="{f(spark_w)}" stroke-linejoin="round"/>'
    else:  # too small for an outline to stay open: a solid spark with a little more body
        spark_el = f'<path d="{pts(star(98, 88, max(13.0, 1.4 * unit)))}" fill="{ACCENT}" stroke="{ACCENT}" stroke-width="{f(.6 * unit)}" stroke-linejoin="round"/>'
    inner_star = ""
    if size >= 96:
        inner_star = f'\n  <path d="{pts(star(36, 24, 6))}" fill="none" stroke="{ACCENT_PALE}" stroke-width="3" stroke-linejoin="round"/>'
    dot = max(5.0, .9 * unit)
    inset = 12 + rim_w / 2
    return f"""<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 256 256">
  <title>ferro</title>
  <defs>
    <linearGradient id="tile" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="{TILE_TOP}"/>
      <stop offset="1" stop-color="{TILE_BOTTOM}"/>
    </linearGradient>
    <linearGradient id="rim" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="{RIM[0]}"/>
      <stop offset=".45" stop-color="{RIM[1]}"/>
      <stop offset="1" stop-color="{RIM[2]}"/>
    </linearGradient>
  </defs>
  <rect x="12" y="12" width="232" height="232" rx="52" fill="url(#tile)"/>
  <path d="{nut}" fill="none" stroke="{STEEL}" stroke-width="{f(nut_w)}" stroke-linejoin="round" stroke-linecap="round"/>
  {spark_el}{inner_star}
  <circle cx="128" cy="128" r="{f(dot)}" fill="#ffffff"/>
  <rect x="{f(inset)}" y="{f(inset)}" width="{f(256 - 2 * inset)}" height="{f(256 - 2 * inset)}" rx="{f(52 - rim_w / 2)}" fill="none" stroke="url(#rim)" stroke-width="{f(rim_w)}"/>
</svg>
"""


def render(size):
    png = resvg_py.svg_to_bytes(svg_string=svg_source(size), width=size, height=size)
    return Image.open(io.BytesIO(bytes(png))).convert("RGBA")


def write_ico(images, path):
    blobs = []
    for image in images:
        out = io.BytesIO()
        image.save(out, "PNG", optimize=True)
        blobs.append(out.getvalue())

    offset = 6 + 16 * len(blobs)
    entries = []
    for image, blob in zip(images, blobs):
        side = 0 if image.width == 256 else image.width
        entries.append(struct.pack("<BBBBHHII", side, side, 0, 0, 1, 32, len(blob), offset))
        offset += len(blob)

    path.write_bytes(struct.pack("<HHH", 0, 1, len(blobs)) + b"".join(entries) + b"".join(blobs))


def main():
    ASSETS.mkdir(exist_ok=True)
    (ASSETS / "ferro.svg").write_text(svg_source(), encoding="utf-8", newline="\n")
    write_ico([render(size) for size in ICO_SIZES], ASSETS / "ferro.ico")
    LOGO_DIR.mkdir(parents=True, exist_ok=True)
    for old in LOGO_DIR.glob("*.png"):
        old.unlink()
    for size in LOGO_SIZES:
        render(size).save(LOGO_DIR / f"{size}.png", optimize=True)
    print(f"wrote assets/ferro.svg, assets/ferro.ico ({', '.join(map(str, ICO_SIZES))}) and ui/assets/logo ({', '.join(map(str, LOGO_SIZES))})")


if __name__ == "__main__":
    main()
