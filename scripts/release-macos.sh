#!/bin/bash
# macOS release packaging, mirroring scripts/release.ps1 on Windows.
#
#   scripts/release-macos.sh
#
# Runs build-macos.sh (release), then writes:
#   dist/ferro-<version>-macos-arm64.zip
#
# The zip contains ferro.app plus LICENSE/README/licenses at the zip root,
# mirroring the Windows zip layout. Output is deterministic for identical input:
# entries are sorted, timestamps clamped, deflate level 9 (zip_release.py).
#
# compile-time env vars honoured (same as Windows): CURSEFORGE_API_KEY,
# FERRO_MSA_CLIENT_ID, FERRO_RELEASE_BUILD (set here).
#
# No DMG: the zip is the shipping artifact. A DMG buys a nicer first-run drag
# experience but is non-deterministic to build without extra tooling; zip is
# what the future in-app updater consumes (the scan's asset naming decision:
# ferro-<v>-macos-arm64.zip) so one artifact serves both channels.
set -euo pipefail

cd "$(dirname "$0")/.."

die() { echo "release-macos.sh: error: $*" >&2; exit 1; }

# Only binaries built here may update themselves in place once self-update ships on
# macOS (self_update::RELEASE_BUILD); dev builds never do. Same contract as Windows.
export FERRO_RELEASE_BUILD=1
# Panic-location strings are compiled into rodata even with `strip = true`, and registry crates carry the
# builder's absolute $HOME/.cargo path (workspace crates are already workspace-relative). A release zip must
# not leak the build machine's user directory, so remap it away here — release-only, since the remap costs a
# full dependency rebuild whenever it flips.
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME/.cargo/registry=/cargo/registry"
./build-macos.sh --release

TARGET_DIR="target/aarch64-apple-darwin/release"
VERSION="$(sed -n '/\[workspace\.package\]/,/^\[/ s/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1)"
[ -n "$VERSION" ] || die "workspace version not found in Cargo.toml"
for f in "$TARGET_DIR/ferro" "$TARGET_DIR/libferro.dylib" "$TARGET_DIR/ferro-ui"; do
  [ -f "$f" ] || die "missing build output: $f"
done
[ -d "$TARGET_DIR/ferro.app" ] || die "missing bundle: $TARGET_DIR/ferro.app"

mkdir -p dist
STAGE="dist/.stage-release-$$"
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/licenses"

cp -R "$TARGET_DIR/ferro.app" "$STAGE/ferro.app"
cp LICENSE "$STAGE/LICENSE"
cp ui/assets/HUGEICONS-LICENSE.txt "$STAGE/licenses/"

# Licence inventory: scripts/generate_licenses.py is target-agnostic except for one
# hardcoded TARGET constant (the Windows triple). Rather than duplicating 500 lines,
# import it and patch the constant to the macOS triple. Needed change for follow-up:
# upstream a --target flag into generate_licenses.py itself.
# The Odin half of the inventory expects a release-tarball layout (LICENSE at the
# root). CI extracts exactly that; a brew install puts LICENSE one level above the
# root, so for brew Odins we assemble an equivalent symlink farm in a temp dir.
echo "==> generating licence notices"
python3 - "$PWD" "$STAGE/licenses" <<'PYEOF'
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True  # importing generate_licenses must not litter scripts/__pycache__

sys.path.insert(0, str(Path(sys.argv[1]) / "scripts"))
import generate_licenses  # noqa: E402

generate_licenses.TARGET = "aarch64-apple-darwin"


def odin_root():
    root = Path(subprocess.run(["odin", "root"], capture_output=True, text=True, check=True).stdout.strip())
    if (root / "LICENSE").is_file():
        return root
    if (root.parent / "LICENSE").is_file():
        # brew layout: <cellar>/libexec is the root but LICENSE lives in <cellar>
        farm = Path(tempfile.mkdtemp(prefix="odin-license-farm-"))
        for entry in root.iterdir():
            (farm / entry.name).symlink_to(entry)
        (farm / "LICENSE").symlink_to(root.parent / "LICENSE")
        return farm
    raise SystemExit(f"error: no LICENSE next to odin root {root} or its parent; pass a tarball install")


packages = generate_licenses.generate(Path(sys.argv[2]), Path(sys.argv[1]), odin_root())
print(f"licences: wrote notices for {len(packages)} crates")
PYEOF

cat > "$STAGE/README.txt" <<EOF
ferro $VERSION - macOS arm64 (unsigned)

Install: unzip, copy ferro.app anywhere (Applications is fine) and open it.
ferro is distributed unsigned, so the first launch needs one extra step. Do it
BEFORE opening the app for the first time:

    xattr -dr com.apple.quarantine /path/to/ferro.app

Alternatively right-click the app and choose Open, then confirm. You only need
either step once per download. ferro never asks for an administrator password.

Why the ordering matters: as long as the quarantine attribute is present,
macOS treats the app as an internet download under assessment. If you open it
from the folder the zip extracted to, macOS runs it translocated — copied to a
random read-only path — instead of where you put it, which breaks in-place
updates and anything that expects the app to stay put; it can keep happening
on every launch. And once macOS has assessed a copy (after the first open),
the attribute becomes sticky: xattr then fails with "Operation not permitted"
on every file in that copy, even after moving it. The reliable escape is to
copy ferro.app to a new folder (a copy is fresh files, not the sticky copy),
delete the original, run the xattr command on the copy, and only then open it.

The CLI lives inside the bundle at ferro.app/Contents/MacOS/ferro and operates
on the same data root; symlink or alias it if you want it on your PATH.
Data root: ~/Library/Application Support/ferro (override with FERRO_HOME).

Requires macOS 14 or later on Apple Silicon. Intel Macs are not supported by
this build. Minecraft 1.19 and later only in this first port: older versions
have no official arm64 natives and are not supported yet.

ferro itself is licensed under GPL-3.0-only; see LICENSE. Licenses for bundled
components and Rust crates are in the licenses folder.
Source code: https://git.cafe/squidllee/ferro
EOF

ZIP="dist/ferro-$VERSION-macos-arm64.zip"
echo "==> zipping $ZIP"
python3 scripts/macos/zip_release.py "$ZIP" "$STAGE/ferro.app" "$STAGE/LICENSE" "$STAGE/README.txt" "$STAGE/licenses"

# sha256 in the same format as the Windows release output.
HASH="$(shasum -a 256 "$ZIP" | awk '{print $1}')"
echo "wrote $ZIP"
echo "sha256 $HASH"
