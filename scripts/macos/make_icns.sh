#!/bin/bash
# Regenerates scripts/macos/ferro.icns from the ferro icon geometry.
#
# Reuses scripts/generate_icon.py (the Windows icon generator) for rendering —
# same geometry, same rasterizer — and packs the standard 10-slot iconset with
# iconutil. Run this when generate_icon.py's geometry changes; the .icns is
# committed so builds never need Python.
#
# Needs: python3 with Pillow and resvg-py==0.5.0 (same as generate_icon.py),
# and iconutil (ships with macOS).
#
#   scripts/macos/make_icns.sh            # writes scripts/macos/ferro.icns
set -euo pipefail

cd "$(dirname "$0")/../.."

command -v iconutil > /dev/null || { echo "make_icns.sh: error: iconutil not found" >&2; exit 1; }

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/ferro.iconset"

python3 - "$WORK" <<'PYEOF'
import sys
from pathlib import Path

sys.path.insert(0, "scripts")
import generate_icon  # noqa: E402 — reuses render() without running main()

iconset = Path(sys.argv[1]) / "ferro.iconset"
slots = [
    ("icon_16x16.png", 16), ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32), ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128), ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256), ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512), ("icon_512x512@2x.png", 1024),
]
for name, size in slots:
    generate_icon.render(size).save(iconset / name, optimize=True)
print(f"rendered {len(slots)} iconset slots")
PYEOF

iconutil -c icns "$WORK/ferro.iconset" -o scripts/macos/ferro.icns
echo "wrote scripts/macos/ferro.icns"
