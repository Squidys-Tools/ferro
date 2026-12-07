#!/usr/bin/env python3
"""Regenerate all Ferro icon PNGs, ICO files, mockup sheets, and the overview board.

Requires Python 3.11+, Pillow, and resvg-py:
    python -m pip install --user Pillow resvg-py==0.5.0
"""

from __future__ import annotations

import io
import math
import struct
import sys
from functools import lru_cache
from pathlib import Path

try:
    import resvg_py
except ImportError as exc:  # pragma: no cover - operator-facing dependency check
    raise SystemExit("resvg-py is required: python -m pip install --user resvg-py==0.5.0") from exc

try:
    from PIL import Image, ImageDraw, ImageFilter, ImageFont
except ImportError as exc:  # pragma: no cover
    raise SystemExit("Pillow is required: python -m pip install --user Pillow") from exc

ROOT = Path(__file__).resolve().parent
SIZES = (16, 24, 32, 48, 64, 128, 256, 512)
ICO_SIZES = (16, 24, 32, 48, 64, 256)
HAND_TUNED = (16, 24, 32)

# (slug, display name, set). Only the owner's two favourites remain; the rest are in git history.
SETS = {
    "favourites": "Owner's favourites",
}
CONCEPT_SETS = [
    ("ferrofluid", "Ferrofluid", "favourites"),
    ("strata", "Strata", "favourites"),
]
CONCEPTS = [(slug, name) for slug, name, _ in CONCEPT_SETS]

# Variations: variations/<concept>/<slug>.svg (256 master only).
VARIATIONS = {
    # concepts with no vector master
    "spark-core": [
        ("pixel-forged", "Pixel Forged"),
        ("riso", "Riso"),
        ("etched", "Etched"),
        ("linocut", "Linocut"),
        ("paper", "Paper cut"),
        ("glass", "Stained glass"),
        ("flat", "Flat"),
        ("line", "Line"),
        ("engraving", "Engraving"),
        ("enamel", "Enamel pin"),
        ("neon", "Neon"),
        ("blueprint", "Blueprint"),
    ],
    "temper": [
        ("pixel", "Pixel"),
    ],
    "damascus": [
        ("etched", "Etched"),
    ],
}
VARIATION_NAMES = {"spark-core": "Spark Core", "temper": "Temper", "damascus": "Damascus"}
VARIATION_SIZES = (48, 256, 512)

FONT_REGULAR = r"C:\Windows\Fonts\segoeui.ttf"
FONT_SEMIBOLD = r"C:\Windows\Fonts\seguisb.ttf"
FONT_BOLD = r"C:\Windows\Fonts\segoeuib.ttf"


def rgb(value: str) -> tuple[int, int, int]:
    value = value.lstrip("#")
    return tuple(int(value[i : i + 2], 16) for i in (0, 2, 4))


def rgba(value: str, alpha: int = 255) -> tuple[int, int, int, int]:
    return rgb(value) + (alpha,)


def font(size: int, weight: str = "regular") -> ImageFont.FreeTypeFont:
    path = {"regular": FONT_REGULAR, "semibold": FONT_SEMIBOLD, "bold": FONT_BOLD}[weight]
    return ImageFont.truetype(path, size)


def source_for(slug: str, size: int) -> Path:
    folder = ROOT / slug
    if size in HAND_TUNED:
        return folder / f"icon-{size}.svg"
    return folder / "icon.svg"


@lru_cache(maxsize=None)
def render_svg(path: str, size: int) -> Image.Image:
    data = resvg_py.svg_to_bytes(
        svg_path=path,
        width=size,
        height=size,
        shape_rendering="geometric_precision",
        image_rendering="optimize_quality",
    )
    return Image.open(io.BytesIO(data)).convert("RGBA")


def icon(slug: str, size: int) -> Image.Image:
    return render_svg(str(source_for(slug, size).resolve()), size).copy()


def render_pngs() -> None:
    for slug, _ in CONCEPTS:
        out_dir = ROOT / slug / "png"
        out_dir.mkdir(parents=True, exist_ok=True)
        for size in SIZES:
            icon(slug, size).save(out_dir / f"icon-{size}.png", optimize=True)


def write_ico(images: list[Image.Image], path: Path) -> None:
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


def render_icos() -> None:
    for slug, _ in CONCEPTS:
        images = [icon(slug, size) for size in ICO_SIZES]
        write_ico(images, ROOT / slug / "icon.ico")


def paste(base: Image.Image, overlay: Image.Image, xy: tuple[int, int]) -> None:
    base.paste(overlay, xy, overlay)


def draw_shadow_panel(
    base: Image.Image,
    box: tuple[int, int, int, int],
    radius: int,
    fill: tuple[int, int, int] | tuple[int, int, int, int],
    outline: tuple[int, int, int] | None = None,
    shadow: bool = True,
) -> None:
    x1, y1, x2, y2 = box
    if shadow:
        layer = Image.new("RGBA", base.size, (0, 0, 0, 0))
        ld = ImageDraw.Draw(layer)
        ld.rounded_rectangle((x1 + 2, y1 + 5, x2 + 2, y2 + 5), radius=radius, fill=(0, 0, 0, 105))
        layer = layer.filter(ImageFilter.GaussianBlur(10))
        base.alpha_composite(layer)
    d = ImageDraw.Draw(base)
    d.rounded_rectangle(box, radius=radius, fill=fill, outline=outline, width=1 if outline else 1)


def text(
    draw: ImageDraw.ImageDraw,
    xy: tuple[int, int],
    value: str,
    size: int,
    color: tuple[int, int, int] | tuple[int, int, int, int],
    weight: str = "regular",
    anchor: str | None = None,
) -> None:
    draw.text(xy, value, font=font(size, weight), fill=color, anchor=anchor)


def draw_start_glyph(draw: ImageDraw.ImageDraw, cx: int, cy: int, scale: float, color: tuple[int, int, int]) -> None:
    gap = max(1, round(2 * scale))
    cell = round(7 * scale)
    for ix in (0, 1):
        for iy in (0, 1):
            x = cx - cell - gap // 2 + ix * (cell + gap)
            y = cy - cell - gap // 2 + iy * (cell + gap)
            draw.rounded_rectangle((x, y, x + cell, y + cell), radius=max(1, round(1.5 * scale)), fill=color)


def draw_search_glyph(draw: ImageDraw.ImageDraw, cx: int, cy: int, color: tuple[int, int, int], scale: float = 1.0) -> None:
    r = round(7 * scale)
    width = max(1, round(2 * scale))
    draw.ellipse((cx - r, cy - r, cx + r, cy + r), outline=color, width=width)
    draw.line((cx + r - 1, cy + r - 1, cx + r + 6, cy + r + 6), fill=color, width=width)


def draw_folder_glyph(draw: ImageDraw.ImageDraw, x: int, y: int, w: int, h: int) -> None:
    yellow = (245, 196, 82)
    dark = (198, 145, 45)
    draw.rounded_rectangle((x, y + h * 0.22, x + w, y + h), radius=3, fill=yellow, outline=dark)
    draw.rounded_rectangle((x, y, x + w * 0.48, y + h * 0.42), radius=3, fill=(255, 213, 112))
    draw.rectangle((x + 2, y + h * 0.38, x + w - 2, y + h - 2), fill=yellow)


def draw_edgeish_glyph(draw: ImageDraw.ImageDraw, cx: int, cy: int, r: int) -> None:
    draw.ellipse((cx - r, cy - r, cx + r, cy + r), fill=(36, 150, 210))
    draw.arc((cx - r + 3, cy - r + 2, cx + r - 2, cy + r - 3), 195, 355, fill=(111, 220, 235), width=max(2, r // 4))
    draw.arc((cx - r + 5, cy - r + 5, cx + r - 3, cy + r - 2), 20, 215, fill=(38, 90, 190), width=max(2, r // 4))


def draw_taskbar(base: Image.Image, box: tuple[int, int, int, int], dark: bool, slug: str) -> None:
    x1, y1, x2, y2 = box
    d = ImageDraw.Draw(base)
    bg = (32, 32, 32, 242) if dark else (243, 243, 243, 242)
    fg = (235, 235, 235) if dark else (40, 40, 40)
    muted = (170, 170, 170) if dark else (105, 105, 105)
    accent = (85, 128, 255)
    draw_shadow_panel(base, box, 12, bg, None, shadow=False)
    center = (x1 + x2) // 2
    cy = (y1 + y2) // 2
    icon_y = cy - 19

    draw_start_glyph(d, center - 168, cy, 1.15, (86, 165, 255) if dark else (0, 120, 215))
    draw_search_glyph(d, center - 120, cy, muted, 1.05)
    # Task view: two overlapping rounded rectangles.
    d.rounded_rectangle((center - 82, cy - 10, center - 60, cy + 10), 3, outline=muted, width=2)
    d.rounded_rectangle((center - 76, cy - 13, center - 54, cy + 7), 3, outline=muted, width=2)

    app_icon = icon(slug, 38)
    paste(base, app_icon, (center - 19, icon_y))
    d.rounded_rectangle((center - 12, y2 - 6, center + 12, y2 - 3), radius=2, fill=accent)

    draw_edgeish_glyph(d, center + 67, cy, 15)
    draw_folder_glyph(d, center + 106, cy - 13, 30, 26)

    # Tray and clock.
    tray_x = x2 - 188
    d.polygon([(tray_x, cy + 5), (tray_x + 7, cy - 3), (tray_x + 14, cy + 5)], outline=muted)
    d.ellipse((tray_x + 27, cy - 4, tray_x + 35, cy + 4), outline=muted, width=2)
    d.line((tray_x + 50, cy - 5, tray_x + 62, cy - 5, tray_x + 57, cy + 4), fill=muted, width=2)
    text(d, (x2 - 106, cy - 18), "14:32", 13, fg)
    text(d, (x2 - 106, cy + 2), "04/12/2026", 11, muted)


def draw_wallpaper(base: Image.Image, box: tuple[int, int, int, int]) -> None:
    x1, y1, x2, y2 = box
    w, h = x2 - x1, y2 - y1
    wall = Image.new("RGB", (w, h), (13, 20, 38))
    px = wall.load()
    top = (18, 38, 78)
    bottom = (9, 11, 25)
    for y in range(h):
        t = y / max(1, h - 1)
        for x in range(w):
            u = x / max(1, w - 1)
            c = tuple(round(top[i] * (1 - t) + bottom[i] * t + 8 * math.sin(u * math.pi)) for i in range(3))
            px[x, y] = c
    overlay = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    od = ImageDraw.Draw(overlay)
    od.ellipse((w * 0.38, -h * 0.28, w * 1.12, h * 0.62), fill=(47, 99, 221, 88))
    od.ellipse((w * 0.05, h * 0.34, w * 0.67, h * 1.3), fill=(95, 63, 190, 65))
    od.ellipse((w * 0.55, h * 0.35, w * 1.18, h * 1.24), fill=(0, 174, 210, 45))
    overlay = overlay.filter(ImageFilter.GaussianBlur(28))
    wall = Image.alpha_composite(wall.convert("RGBA"), overlay)
    wd = ImageDraw.Draw(wall)
    # A sparse field of tiny stars.
    for i in range(38):
        x = (37 * i + 19) % w
        y = (53 * i + 11) % h
        a = 60 + (i * 17) % 90
        wd.point((x, y), fill=(255, 255, 255, a))
    base.alpha_composite(wall, (x1, y1))


def draw_shortcut_arrow(draw: ImageDraw.ImageDraw, x: int, y: int, scale: int = 1) -> None:
    s = 18 * scale
    draw.rounded_rectangle((x, y, x + s, y + s), radius=4 * scale, fill=(245, 245, 245), outline=(170, 170, 170))
    color = (0, 120, 215)
    draw.line((x + 4 * scale, y + 9 * scale, x + 12 * scale, y + 9 * scale), fill=color, width=2 * scale)
    draw.line((x + 12 * scale, y + 9 * scale, x + 8 * scale, y + 5 * scale), fill=color, width=2 * scale)
    draw.line((x + 12 * scale, y + 9 * scale, x + 8 * scale, y + 13 * scale), fill=color, width=2 * scale)


def draw_desktop(base: Image.Image, box: tuple[int, int, int, int], slug: str) -> None:
    x1, y1, x2, y2 = box
    draw_wallpaper(base, box)
    d = ImageDraw.Draw(base)
    # Desktop icons.
    ic = icon(slug, 58)
    ix, iy = x1 + 32, y1 + 28
    paste(base, ic, (ix, iy))
    draw_shortcut_arrow(d, ix - 2, iy + 40, 1)
    # Label shadow and label.
    text(d, (ix + 29, iy + 68), "ferro", 13, (0, 0, 0, 180), anchor="ma")
    text(d, (ix + 29, iy + 66), "ferro", 13, (255, 255, 255), anchor="ma")

    # A simple recycle-bin-like second icon for scale and realism.
    bx, by = x1 + 32, y1 + 132
    d.rounded_rectangle((bx + 10, by + 12, bx + 40, by + 49), radius=3, fill=(190, 204, 220), outline=(100, 118, 140))
    d.rectangle((bx + 7, by + 8, bx + 43, by + 14), fill=(215, 226, 238), outline=(100, 118, 140))
    d.line((bx + 17, by + 20, bx + 17, by + 42), fill=(120, 137, 156), width=2)
    d.line((bx + 25, by + 20, bx + 25, by + 42), fill=(120, 137, 156), width=2)
    d.line((bx + 33, by + 20, bx + 33, by + 42), fill=(120, 137, 156), width=2)
    text(d, (bx + 25, by + 55), "Recycle Bin", 12, (255, 255, 255), anchor="ma")


def draw_start_menu(base: Image.Image, box: tuple[int, int, int, int], slug: str) -> None:
    x1, y1, x2, y2 = box
    draw_shadow_panel(base, box, 14, (32, 32, 32, 246), (70, 70, 70), shadow=True)
    d = ImageDraw.Draw(base)
    fg = (238, 238, 238)
    muted = (176, 176, 176)
    # Search field.
    sx1, sy1, sx2, sy2 = x1 + 28, y1 + 24, x2 - 28, y1 + 62
    d.rounded_rectangle((sx1, sy1, sx2, sy2), radius=19, fill=(45, 45, 45), outline=(82, 82, 82))
    draw_search_glyph(d, sx1 + 24, (sy1 + sy2) // 2, (150, 150, 150), 0.75)
    text(d, (sx1 + 43, sy1 + 9), "Type here to search", 13, (145, 145, 145))

    text(d, (x1 + 30, y1 + 82), "Pinned", 15, fg, "semibold")
    d.rounded_rectangle((x2 - 112, y1 + 78, x2 - 28, y1 + 106), radius=5, fill=(48, 48, 48), outline=(78, 78, 78))
    text(d, (x2 - 70, y1 + 85), "All apps  >", 11, fg, anchor="mm")

    # Pinned grid. Ferro is first and sits on its Start tile.
    grid_x = x1 + 30
    grid_y = y1 + 124
    cell_w = 106
    entries = [
        ("ferro", slug),
        ("Edge", None),
        ("Explorer", None),
        ("Store", None),
        ("Terminal", None),
        ("Settings", None),
    ]
    for i, (label, kind) in enumerate(entries):
        col = i % 5
        row = i // 5
        cx = grid_x + col * cell_w + 45
        cy = grid_y + row * 82
        if kind:
            d.rounded_rectangle((cx - 25, cy - 25, cx + 25, cy + 25), radius=10, fill=(41, 55, 86), outline=(85, 128, 255))
            paste(base, icon(slug, 38), (cx - 19, cy - 19))
        elif label == "Edge":
            draw_edgeish_glyph(d, cx, cy, 18)
        elif label == "Explorer":
            draw_folder_glyph(d, cx - 18, cy - 15, 36, 30)
        elif label == "Store":
            d.rounded_rectangle((cx - 15, cy - 15, cx + 15, cy + 15), 4, fill=(60, 135, 220))
            d.rectangle((cx - 9, cy - 8, cx + 9, cy + 10), outline=(235, 245, 255), width=2)
        elif label == "Terminal":
            d.rounded_rectangle((cx - 17, cy - 15, cx + 17, cy + 15), 4, fill=(24, 24, 24), outline=(100, 100, 100))
            text(d, (cx - 11, cy - 11), ">_", 13, (220, 220, 220), "semibold")
        else:
            d.ellipse((cx - 16, cy - 16, cx + 16, cy + 16), outline=(170, 170, 170), width=3)
            d.ellipse((cx - 5, cy - 5, cx + 5, cy + 5), fill=(170, 170, 170))
        text(d, (cx, cy + 31), label, 10, muted, anchor="ma")

    text(d, (x1 + 30, y1 + 270), "Recommended", 15, fg, "semibold")
    rec_y = y1 + 290
    for i, (name, detail) in enumerate((("ferro-ui.exe", "Recently added"), ("modpack.mrpack", "2 hours ago"))):
        yy = rec_y + i * 36
        if i == 0:
            paste(base, icon(slug, 28), (x1 + 34, yy - 3))
        else:
            d.rounded_rectangle((x1 + 36, yy - 1, x1 + 60, yy + 25), radius=3, fill=(96, 120, 170))
            d.polygon([(x1 + 48, yy + 24), (x1 + 60, yy + 24), (x1 + 60, yy + 12)], fill=(68, 88, 130))
        text(d, (x1 + 74, yy - 1), name, 12, fg)
        text(d, (x1 + 74, yy + 18), detail, 10, muted)

    # User and power controls.
    d.line((x1 + 24, y2 - 62, x2 - 24, y2 - 62), fill=(58, 58, 58), width=1)
    d.ellipse((x1 + 28, y2 - 48, x1 + 58, y2 - 18), fill=(85, 128, 255))
    text(d, (x1 + 43, y2 - 34), "C", 13, (255, 255, 255), "semibold", anchor="mm")
    text(d, (x1 + 68, y2 - 41), "chris", 12, fg)
    d.ellipse((x2 - 52, y2 - 44, x2 - 28, y2 - 20), outline=muted, width=2)
    d.line((x2 - 40, y2 - 52, x2 - 40, y2 - 38), fill=muted, width=2)


def draw_document_icon(draw: ImageDraw.ImageDraw, x: int, y: int, color: tuple[int, int, int], label: str | None = None) -> None:
    draw.rounded_rectangle((x + 8, y + 4, x + 42, y + 52), radius=4, fill=(235, 239, 245), outline=(160, 170, 184))
    draw.polygon([(x + 32, y + 4), (x + 42, y + 14), (x + 32, y + 14)], fill=(196, 205, 217))
    draw.rectangle((x + 14, y + 20, x + 36, y + 23), fill=color)
    draw.rectangle((x + 14, y + 29, x + 36, y + 31), fill=(165, 174, 187))
    draw.rectangle((x + 14, y + 36, x + 30, y + 38), fill=(165, 174, 187))
    if label:
        text(draw, (x + 25, y + 56), label, 10, (64, 64, 64), anchor="ma")


def draw_explorer(base: Image.Image, box: tuple[int, int, int, int], slug: str) -> None:
    x1, y1, x2, y2 = box
    draw_shadow_panel(base, box, 10, (249, 249, 249), (185, 185, 185), shadow=True)
    d = ImageDraw.Draw(base)
    # Title bar and toolbar.
    d.rounded_rectangle(box, radius=10, fill=(249, 249, 249), outline=(185, 185, 185))
    d.rectangle((x1 + 1, y1 + 1, x2 - 1, y1 + 42), fill=(243, 243, 243))
    draw_folder_glyph(d, x1 + 14, y1 + 11, 24, 21)
    text(d, (x1 + 46, y1 + 12), "ferro - File Explorer", 12, (42, 42, 42))
    for i, glyph in enumerate(("−", "□", "×")):
        text(d, (x2 - 104 + i * 34, y1 + 10), glyph, 15, (55, 55, 55))
    d.rectangle((x1 + 1, y1 + 42, x2 - 1, y1 + 88), fill=(247, 247, 247))
    for xx, label in ((x1 + 18, "New"), (x1 + 68, "Cut"), (x1 + 115, "Copy"), (x1 + 168, "Paste"), (x1 + 232, "Share")):
        text(d, (xx, y1 + 56), label, 11, (55, 55, 55))
    d.line((x1, y1 + 88, x2, y1 + 88), fill=(220, 220, 220))
    d.rectangle((x1 + 150, y1 + 96, x2 - 170, y1 + 124), fill=(255, 255, 255), outline=(205, 205, 205))
    text(d, (x1 + 164, y1 + 101), "This PC > Apps > ferro", 11, (82, 82, 82))
    d.rounded_rectangle((x2 - 158, y1 + 96, x2 - 12, y1 + 124), radius=3, fill=(255, 255, 255), outline=(205, 205, 205))
    text(d, (x2 - 145, y1 + 101), "Search ferro", 11, (112, 112, 112))

    # Navigation pane.
    nav_x2 = x1 + 145
    d.rectangle((x1 + 1, y1 + 125, nav_x2, y2 - 2), fill=(244, 244, 244))
    for i, item in enumerate(("Home", "Gallery", "OneDrive", "This PC", "Desktop", "Downloads")):
        yy = y1 + 140 + i * 30
        if item == "This PC":
            d.rounded_rectangle((x1 + 8, yy - 5, nav_x2 - 8, yy + 21), radius=4, fill=(232, 241, 252))
        text(d, (x1 + 30, yy), item, 11, (50, 50, 50))
    d.line((nav_x2, y1 + 125, nav_x2, y2), fill=(221, 221, 221))

    # Large icons view.
    ix, iy = x1 + 190, y1 + 158
    paste(base, icon(slug, 64), (ix, iy))
    text(d, (ix + 32, iy + 73), "ferro-ui.exe", 11, (45, 45, 45), anchor="ma")
    d.rounded_rectangle((ix - 12, iy - 8, ix + 104, iy + 98), radius=5, outline=(0, 120, 215), width=2)

    draw_document_icon(d, x1 + 330, y1 + 154, (85, 128, 255), "ferro.dll")
    draw_document_icon(d, x1 + 465, y1 + 154, (110, 110, 110), "config.toml")
    draw_document_icon(d, x1 + 600, y1 + 154, (82, 150, 92), "README.md")
    text(d, (x1 + 190, y2 - 34), "4 items", 11, (90, 90, 90))
    text(d, (x2 - 140, y2 - 34), "Large icons", 11, (90, 90, 90))


def draw_app_chrome(base: Image.Image, box: tuple[int, int, int, int], slug: str) -> None:
    x1, y1, x2, y2 = box
    draw_shadow_panel(base, box, 12, (16, 17, 19), (55, 64, 90), shadow=True)
    d = ImageDraw.Draw(base)
    top_h = 76
    # Logo area: icon plus product wordmark.
    paste(base, icon(slug, 34), (x1 + 22, y1 + 21))
    text(d, (x1 + 62, y1 + 22), "ferro", 26, (237, 239, 244), "semibold")
    # Centered navigation.
    nav = ("Home", "Instances", "Browse", "Settings")
    widths = [64, 92, 76, 84]
    total = sum(widths) + 12
    nx = (x1 + x2 - total) // 2
    for i, (label, ww) in enumerate(zip(nav, widths)):
        selected = i == 0
        if selected:
            d.rounded_rectangle((nx, y1 + 20, nx + ww, y1 + 56), radius=8, fill=(34, 38, 48))
        color = (237, 239, 244) if selected else (154, 162, 176)
        text(d, (nx + ww // 2, y1 + 32), label, 12, color, anchor="mm")
        nx += ww + 4
    # Avatar and window controls.
    avx = x2 - 166
    d.rounded_rectangle((avx, y1 + 23, avx + 32, y1 + 55), radius=8, fill=(85, 128, 255))
    text(d, (avx + 16, y1 + 38), "C", 13, (255, 255, 255), "semibold", anchor="mm")
    for i, glyph in enumerate(("−", "□", "×")):
        cx = x2 - 108 + i * 36
        if glyph == "×":
            d.line((cx - 5, y1 + 33, cx + 5, y1 + 43), fill=(170, 176, 188), width=2)
            d.line((cx + 5, y1 + 33, cx - 5, y1 + 43), fill=(170, 176, 188), width=2)
        elif glyph == "□":
            d.rectangle((cx - 5, y1 + 33, cx + 5, y1 + 43), outline=(170, 176, 188), width=2)
        else:
            d.line((cx - 5, y1 + 38, cx + 5, y1 + 38), fill=(170, 176, 188), width=2)
    # Content glimpse below the top bar.
    cy = y1 + top_h + 18
    d.rounded_rectangle((x1 + 24, cy, x1 + 210, cy + 34), radius=8, fill=(85, 128, 255))
    text(d, (x1 + 117, cy + 15), "Launch", 13, (255, 255, 255), "semibold", anchor="mm")
    d.rounded_rectangle((x1 + 224, cy, x1 + 340, cy + 34), radius=8, fill=(27, 29, 35), outline=(48, 53, 65))
    text(d, (x1 + 282, cy + 15), "Open", 13, (225, 229, 237), anchor="mm")
    d.rounded_rectangle((x1 + 24, cy + 52, x2 - 24, cy + 104), radius=10, fill=(22, 24, 30), outline=(45, 51, 64))
    text(d, (x1 + 44, cy + 66), "Survival Plus", 14, (232, 235, 242), "semibold")
    text(d, (x1 + 44, cy + 86), "Minecraft 1.21.4 · Fabric · 84 mods", 11, (151, 159, 173))


def draw_tray(base: Image.Image, box: tuple[int, int, int, int], slug: str) -> None:
    x1, y1, x2, y2 = box
    draw_shadow_panel(base, box, 12, (32, 32, 32), None, shadow=False)
    d = ImageDraw.Draw(base)
    cx = x1 + 42
    cy = y1 + 58
    d.polygon([(cx - 8, cy + 5), (cx, cy - 4), (cx + 8, cy + 5)], outline=(178, 178, 178), width=2)
    # Other tray glyphs.
    d.ellipse((cx + 34, cy - 7, cx + 48, cy + 7), outline=(178, 178, 178), width=2)
    d.line((cx + 68, cy - 7, cx + 82, cy + 7), fill=(178, 178, 178), width=2)
    d.line((cx + 82, cy - 7, cx + 68, cy + 7), fill=(178, 178, 178), width=2)
    # Ferro is pasted at exactly 16 px.
    tray_icon = icon(slug, 16)
    paste(base, tray_icon, (cx + 104, cy - 8))
    d.rounded_rectangle((cx + 101, cy + 13, cx + 123, cy + 16), radius=2, fill=(85, 128, 255))
    text(d, (cx + 144, cy - 10), "ferro — running", 13, (226, 226, 226))
    text(d, (cx + 144, cy + 9), "16 px tray icon", 11, (154, 154, 154))
    # Magnification is separate evidence; the actual 16 px icon is above.
    zoom = tray_icon.resize((64, 64), Image.Resampling.NEAREST)
    zx = x2 - 100
    d.rounded_rectangle((zx - 8, y1 + 20, zx + 72, y1 + 100), radius=9, fill=(18, 19, 22), outline=(64, 64, 64))
    paste(base, zoom, (zx, y1 + 28))
    text(d, (zx + 32, y1 + 92), "×4", 10, (150, 150, 150), anchor="ma")


def draw_size_grid(base: Image.Image, box: tuple[int, int, int, int], slug: str) -> None:
    x1, y1, x2, y2 = box
    mid = (x1 + x2) // 2
    panel_gap = 18
    panels = [
        (x1, y1, mid - panel_gap // 2, y2, (16, 17, 19), "Dark"),
        (mid + panel_gap // 2, y1, x2, y2, (238, 240, 244), "Light"),
    ]
    placements = [
        (512, 24, 68),
        (256, 586, 24),
        (128, 586, 310),
        (64, 744, 334),
        (48, 586, 480),
        (32, 658, 486),
        (24, 714, 490),
        (16, 762, 494),
    ]
    for px1, py1, px2, py2, bg, label in panels:
        draw_shadow_panel(base, (px1, py1, px2, py2), 14, bg, None, shadow=False)
        d = ImageDraw.Draw(base)
        text(d, (px1 + 24, py1 + 20), label, 15, (226, 230, 238) if label == "Dark" else (45, 48, 55), "semibold")
        for size, ox, oy in placements:
            # The offsets are designed for a 820 x 650 panel.
            ic = icon(slug, size)
            x = px1 + ox
            y = py1 + oy
            paste(base, ic, (x, y))
            label_y = y + size + 5
            if size >= 128:
                label_y = y + size + 8
            if x + size < px2 and label_y < py2 - 8:
                text(d, (x + size / 2, label_y), str(size), 10, (135, 142, 155) if label == "Dark" else (95, 100, 110), anchor="ma")


def mockup(slug: str, name: str) -> None:
    W, H = 1800, 1680
    base = Image.new("RGBA", (W, H), (24, 26, 31, 255))
    d = ImageDraw.Draw(base)
    text(d, (48, 28), name, 30, (238, 241, 247), "semibold")
    group = next(g for sl, _, g in CONCEPT_SETS if sl == slug)
    text(d, (48, 64), f"Ferro app icon concept · {slug} · {SETS[group].lower()}", 15, (154, 162, 176))

    text(d, (48, 104), "Windows taskbar", 15, (194, 199, 210), "semibold")
    draw_taskbar(base, (48, 132, 868, 194), True, slug)
    draw_taskbar(base, (48, 210, 868, 272), False, slug)

    text(d, (48, 298), "Desktop shortcut", 15, (194, 199, 210), "semibold")
    draw_desktop(base, (48, 326, 868, 540), slug)

    text(d, (900, 104), "Start menu tile and pinned list", 15, (194, 199, 210), "semibold")
    draw_start_menu(base, (900, 132, 1752, 556), slug)

    text(d, (48, 568), "File Explorer large icons", 15, (194, 199, 210), "semibold")
    draw_explorer(base, (48, 596, 868, 916), slug)

    text(d, (900, 568), "Ferro title bar", 15, (194, 199, 210), "semibold")
    draw_app_chrome(base, (900, 596, 1752, 804), slug)
    text(d, (900, 830), "System tray", 15, (194, 199, 210), "semibold")
    draw_tray(base, (900, 858, 1752, 916), slug)

    text(d, (48, 946), "Rendered sizes", 15, (194, 199, 210), "semibold")
    draw_size_grid(base, (48, 974, 1752, 1648), slug)

    out = ROOT / slug / "mockup.png"
    base.convert("RGB").save(out, optimize=True)


def draw_cell(
    base: Image.Image,
    box: tuple[int, int, int, int],
    bg: tuple[int, int, int],
    slug: str,
    size: int,
) -> None:
    x1, y1, x2, y2 = box
    d = ImageDraw.Draw(base)
    d.rounded_rectangle(box, radius=12, fill=bg)
    ic = icon(slug, size)
    paste(base, ic, (round((x1 + x2 - size) / 2), round((y1 + y2 - size) / 2)))


def overview() -> None:
    W = 1800
    row_h = 292
    section_h = 56
    top = 116
    groups = list(dict.fromkeys(group for _, _, group in CONCEPT_SETS))
    H = top + row_h * len(CONCEPT_SETS) + section_h * len(groups) + 34
    base = Image.new("RGBA", (W, H), (24, 26, 31, 255))
    d = ImageDraw.Draw(base)
    text(d, (48, 28), "Ferro app icon concepts", 32, (238, 241, 247), "semibold")
    text(d, (48, 68), "256, 48 and 16 px on dark and light", 15, (154, 162, 176))

    headers = [
        (300, "256 · dark"),
        (590, "256 · light"),
        (910, "48 · dark"),
        (1048, "48 · light"),
        (1186, "16 · dark"),
        (1300, "16 · light"),
        (1438, "16 px ×8"),
    ]
    for x, label in headers:
        text(d, (x, 78), label, 12, (154, 162, 176), "semibold")

    y = top
    current = None
    for row, (slug, name, group) in enumerate(CONCEPT_SETS):
        if group != current:
            current = group
            text(d, (48, y + 10), SETS[group], 18, (143, 172, 255), "semibold")
            d.line((48, y + 42, W - 48, y + 42), fill=(48, 53, 65), width=1)
            y += section_h
        if row % 2 == 0:
            d.rectangle((28, y - 8, W - 28, y + row_h - 18), fill=(28, 30, 36))
        text(d, (48, y + 94), name, 21, (235, 238, 245), "semibold")
        text(d, (48, y + 126), slug, 13, (137, 145, 160))

        draw_cell(base, (300, y, 570, y + 270), (16, 17, 19), slug, 256)
        draw_cell(base, (590, y, 860, y + 270), (238, 240, 244), slug, 256)
        draw_cell(base, (900, y + 80, 1018, y + 198), (16, 17, 19), slug, 48)
        draw_cell(base, (1038, y + 80, 1156, y + 198), (238, 240, 244), slug, 48)
        draw_cell(base, (1180, y + 92, 1260, y + 172), (16, 17, 19), slug, 16)
        draw_cell(base, (1288, y + 92, 1368, y + 172), (238, 240, 244), slug, 16)
        d.rounded_rectangle((1430, y + 60, 1566, y + 196), radius=12, fill=(16, 17, 19))
        z = icon(slug, 16).resize((128, 128), Image.Resampling.NEAREST)
        paste(base, z, (1434, y + 64))
        text(d, (1498, y + 204), "nearest-neighbour magnification", 10, (111, 118, 132), anchor="ma")
        y += row_h

    out = ROOT / "overview.png"
    base.convert("RGB").save(out, optimize=True)


def render_variations() -> None:
    """PNGs for each variation plus variations/overview.png: the current master beside its variations."""
    masters = dict(CONCEPTS)
    names = masters | VARIATION_NAMES
    cell, gap, left, top, row_h, wrap_h, max_cols = 256, 28, 48, 120, 400, 364, 4
    counts = [len(v) + (k in masters) for k, v in VARIATIONS.items()]
    cols = min(max_cols, max(counts))
    W = left * 2 + cols * cell + (cols - 1) * gap
    H = top + sum(row_h + wrap_h * ((n - 1) // max_cols) for n in counts) + 20
    base = Image.new("RGBA", (W, H), (17, 18, 22, 255))
    d = ImageDraw.Draw(base)
    text(d, (left, 28), "Shortlist", 32, (238, 241, 247), "semibold")
    text(d, (left, 70), "256 px masters, each at 48 px underneath.", 15, (154, 162, 176))
    y = top
    for concept, variants in VARIATIONS.items():
        text(d, (left, y), names[concept], 20, (143, 172, 255), "semibold")
        entries = [(ROOT / concept / "icon.svg", "Current")] if concept in masters else []
        for slug, label in variants:
            src = ROOT / "variations" / concept / f"{slug}.svg"
            out_dir = ROOT / "variations" / concept / "png"
            out_dir.mkdir(parents=True, exist_ok=True)
            for size in VARIATION_SIZES:
                render_svg(str(src.resolve()), size).save(out_dir / f"{slug}-{size}.png", optimize=True)
            entries.append((src, label))
        for i, (src, label) in enumerate(entries):
            x = left + (i % max_cols) * (cell + gap)
            yy = y + (i // max_cols) * wrap_h
            text(d, (x, yy + 36), label, 15, (137, 145, 160) if label == "Current" else (220, 224, 232), "semibold")
            paste(base, render_svg(str(src.resolve()), 256), (x, yy + 62))
            d.rounded_rectangle((x, yy + 326, x + 64, yy + 390), radius=10, fill=(32, 33, 38))
            paste(base, render_svg(str(src.resolve()), 48), (x + 8, yy + 334))
        y += row_h + wrap_h * ((len(entries) - 1) // max_cols)
    base.convert("RGB").save(ROOT / "variations" / "overview.png", optimize=True)


def validate_sources() -> None:
    for concept, variants in VARIATIONS.items():
        for slug, _ in variants:
            src = ROOT / "variations" / concept / f"{slug}.svg"
            body = src.read_text(encoding="utf-8")
            if "<image" in body or "<filter" in body:
                raise SystemExit(f"{src}: rasters and filters are not allowed")
    for slug, _ in CONCEPTS:
        for file in (ROOT / slug).glob("icon*.svg"):
            # Parse and rasterise once as a validation pass; small files are cheap.
            resvg_py.svg_to_bytes(svg_path=str(file.resolve()), width=32, height=32)
        missing = [f"icon-{s}.svg" for s in HAND_TUNED if not (ROOT / slug / f"icon-{s}.svg").exists()]
        if not (ROOT / slug / "icon.svg").exists():
            missing.append("icon.svg")
        if missing:
            raise SystemExit(f"{slug}: missing {', '.join(missing)}")


def main() -> None:
    validate_sources()
    render_pngs()
    render_icos()
    for slug, name in CONCEPTS:
        mockup(slug, name)
    overview()
    render_variations()
    print(f"regenerated {len(CONCEPTS)} concepts and {sum(map(len, VARIATIONS.values()))} variations in {ROOT}")


if __name__ == "__main__":
    main()
