#!/usr/bin/env python3
"""Regenerate assets/ferro.svg and assets/ferro.ico from the same vector shapes."""

import io
import struct
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
ASSETS = ROOT / "assets"
SIZES = (16, 24, 32, 48, 256)

CANVAS_TOP = "#1a2130"
CANVAS_BOTTOM = "#10151f"
BORDER = "#303a4f"
ACCENT = "#5580ff"
ACCENT_LIGHT = "#86a4ff"
ACCENT_DARK = "#3f66d6"

RECT = (14.0, 14.0, 242.0, 242.0)
RADIUS = 52.0
TOP_FACE = ((128.0, 54.0), (198.0, 95.0), (128.0, 136.0), (58.0, 95.0))
LEFT_FACE = ((58.0, 95.0), (128.0, 136.0), (128.0, 206.0), (58.0, 165.0))
RIGHT_FACE = ((198.0, 95.0), (128.0, 136.0), (128.0, 206.0), (198.0, 165.0))
HIGHLIGHT = ((91.0, 94.0), (128.0, 115.0), (165.0, 94.0))


def hex_rgb(value):
    value = value.lstrip("#")
    return tuple(int(value[i : i + 2], 16) for i in (0, 2, 4))


def mix(a, b, t):
    return tuple(round(a[i] + (b[i] - a[i]) * t) for i in range(3))


def svg_source():
    top = " ".join(f"{x:g},{y:g}" for x, y in TOP_FACE)
    left = " ".join(f"{x:g},{y:g}" for x, y in LEFT_FACE)
    right = " ".join(f"{x:g},{y:g}" for x, y in RIGHT_FACE)
    highlight = " ".join(f"{x:g},{y:g}" for x, y in HIGHLIGHT)
    return f'''<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="0 0 256 256">
  <defs>
    <linearGradient id="canvas" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="{CANVAS_TOP}"/>
      <stop offset="1" stop-color="{CANVAS_BOTTOM}"/>
    </linearGradient>
  </defs>
  <rect x="{RECT[0]:g}" y="{RECT[1]:g}" width="{RECT[2] - RECT[0]:g}" height="{RECT[3] - RECT[1]:g}" rx="{RADIUS:g}" fill="url(#canvas)"/>
  <rect x="{RECT[0] + 2:g}" y="{RECT[1] + 2:g}" width="{RECT[2] - RECT[0] - 4:g}" height="{RECT[3] - RECT[1] - 4:g}" rx="{RADIUS - 2:g}" fill="none" stroke="{BORDER}" stroke-width="2"/>
  <polygon points="{left}" fill="{ACCENT_DARK}"/>
  <polygon points="{right}" fill="{ACCENT}"/>
  <polygon points="{top}" fill="{ACCENT_LIGHT}"/>
  <polyline points="{highlight}" fill="none" stroke="#ffffff" stroke-opacity="0.28" stroke-width="4" stroke-linecap="round" stroke-linejoin="round"/>
</svg>
'''


def scale_points(points, factor):
    return [(x * factor, y * factor) for x, y in points]


def render(size):
    supersample = 4
    n = size * supersample
    factor = n / 256.0
    image = Image.new("RGBA", (n, n), (0, 0, 0, 0))

    top_rgb = hex_rgb(CANVAS_TOP)
    bottom_rgb = hex_rgb(CANVAS_BOTTOM)
    gradient = Image.new("RGBA", (n, n))
    px = gradient.load()
    for y in range(n):
        color = mix(top_rgb, bottom_rgb, y / max(1, n - 1)) + (255,)
        for x in range(n):
            px[x, y] = color

    mask = Image.new("L", (n, n), 0)
    mask_draw = ImageDraw.Draw(mask)
    rect = tuple(v * factor for v in RECT)
    mask_draw.rounded_rectangle(rect, radius=RADIUS * factor, fill=255)
    image.paste(gradient, (0, 0), mask)

    draw = ImageDraw.Draw(image)
    inset = 2.0 * factor
    draw.rounded_rectangle(
        (rect[0] + inset, rect[1] + inset, rect[2] - inset, rect[3] - inset),
        radius=(RADIUS - 2.0) * factor,
        outline=hex_rgb(BORDER) + (255,),
        width=max(1, round(2.0 * factor)),
    )

    draw.polygon(scale_points(LEFT_FACE, factor), fill=hex_rgb(ACCENT_DARK) + (255,))
    draw.polygon(scale_points(RIGHT_FACE, factor), fill=hex_rgb(ACCENT) + (255,))
    draw.polygon(scale_points(TOP_FACE, factor), fill=hex_rgb(ACCENT_LIGHT) + (255,))

    edge = (9, 14, 24, 42)
    edge_width = max(1, round(1.5 * factor))
    for face in (LEFT_FACE, RIGHT_FACE, TOP_FACE):
        closed = list(face) + [face[0]]
        draw.line(scale_points(closed, factor), fill=edge, width=edge_width, joint="curve")
    draw.line(
        scale_points(HIGHLIGHT, factor),
        fill=(255, 255, 255, 72),
        width=max(1, round(4.0 * factor)),
        joint="curve",
    )

    return image.resize((size, size), Image.Resampling.LANCZOS)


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
    images = [render(size) for size in SIZES]
    write_ico(images, ASSETS / "ferro.ico")
    print(f"wrote {ASSETS / 'ferro.svg'} and {ASSETS / 'ferro.ico'} ({', '.join(map(str, SIZES))})")


if __name__ == "__main__":
    main()
