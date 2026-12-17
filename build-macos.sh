#!/bin/bash
# One-command macOS build, the equivalent of build.ps1 on Windows.
#
#   ./build-macos.sh             release build (default)
#   ./build-macos.sh --debug     debug build (faster to compile, for dev loops)
#
# Produces, in target/aarch64-apple-darwin/{release,debug}/:
#   ferro            CLI binary
#   libferro.dylib   core cdylib (crates/ffi), dlopen'd by the UI
#   ferro-ui         UI binary (Odin) — also embedded with the Info.plist section
#   ferro.app        assembled + adhoc-signed app bundle (scripts/macos/bundle.sh)
#
# The MSL shader is compiled offline with xcrun metal/metallib into
# ui/.generated/shaders.metallib, mirroring ferro's Windows design of never
# compiling shaders at runtime (spike/reports/phase0-metal.md section 3).
#
# Requires: rustup toolchain with the aarch64-apple-darwin target, Odin dev-2026-12,
# and full Xcode (for the metal toolchain — Command Line Tools alone do not ship it).
set -euo pipefail

cd "$(dirname "$0")"

PROFILE="release"
for arg in "$@"; do
  case "$arg" in
    --debug) PROFILE="debug" ;;
    --release) PROFILE="release" ;;
    *) echo "build-macos.sh: error: unknown argument: $arg" >&2; exit 1 ;;
  esac
done

TARGET="aarch64-apple-darwin"
MIN_MACOS="14.0"
TARGET_DIR="target/$TARGET/$PROFILE"

die() { echo "build-macos.sh: error: $*" >&2; exit 1; }

workspace_version() {
  sed -n '/\[workspace\.package\]/,/^\[/ s/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n 1
}

if [ "$(uname -s)" != "Darwin" ]; then
  die "this script only runs on macOS"
fi
if [ "$(uname -m)" != "arm64" ]; then
  echo "build-macos.sh: warning: host is $(uname -m), not arm64; cross-compiling to arm64 needs"
  echo "  'rustup target add $TARGET' and the build is untested on Intel hosts."
fi

# --- preflight tools ----------------------------------------------------------
command -v cargo > /dev/null || die "cargo not found (install rustup)"
xcrun -f metal > /dev/null 2>&1 || die "'xcrun metal' not found — install full Xcode (the metal toolchain is not in the Command Line Tools)"
ODIN="${ODIN:-}"
if [ -z "$ODIN" ]; then
  ODIN="$(command -v odin || true)"
fi
[ -n "$ODIN" ] || die "odin not found on PATH (set \$ODIN to the binary; want dev-2026-12)"

# --- 1. MSL shader -> ui/.generated/shaders.metallib --------------------------
# Compiled first: it is fast, independent of cargo/odin, and the UI package #loads
# this file at compile time — having it in place early means the shader step is
# never the thing that breaks a dev loop while other streams land.
# ui/shaders.metal is the real twin of ui/shaders.hlsl and is being written in parallel
# with this script; until it lands, fall back to the validated spike copy so the whole
# pipeline (and the UI's #load contract) can already be exercised end to end.
SHADER_SRC="ui/shaders.metal"
if [ ! -f "$SHADER_SRC" ]; then
  echo "==> warning: ui/shaders.metal does not exist yet — falling back to spike/macos/gfx/shaders.metal"
  echo "    (delete ui/.generated/shaders.metallib and rebuild once the real shader lands)"
  SHADER_SRC="spike/macos/gfx/shaders.metal"
  [ -f "$SHADER_SRC" ] || die "no shader source available: neither ui/shaders.metal nor $SHADER_SRC exists"
fi
GEN_DIR="ui/.generated"
AIR="$GEN_DIR/shaders.air"
METALLIB="$GEN_DIR/shaders.metallib"
METALLIB_SOURCE_STAMP="$GEN_DIR/shaders.metallib.source"
mkdir -p "$GEN_DIR"
# Rebuild when the metallib is missing, when the source is newer, or when the source
# *path* changed since the last build (the spike fallback switching over to the real
# ui/shaders.metal must never leave stale spike bytecode in place — mtimes alone can't
# be trusted for that because checkout order is arbitrary).
STAMPED_SOURCE=""
if [ -f "$METALLIB_SOURCE_STAMP" ]; then
  STAMPED_SOURCE="$(cat "$METALLIB_SOURCE_STAMP")"
fi
if [ ! -f "$METALLIB" ] || [ "$METALLIB" -ot "$SHADER_SRC" ] || [ "$STAMPED_SOURCE" != "$SHADER_SRC" ]; then
  echo "==> xcrun metal ($SHADER_SRC, deployment target macosx$MIN_MACOS)"
  xcrun metal -std=metal3.1 "-mmacosx-version-min=$MIN_MACOS" -c "$SHADER_SRC" -o "$AIR"
  xcrun metallib "$AIR" -o "$METALLIB"
  printf '%s\n' "$SHADER_SRC" > "$METALLIB_SOURCE_STAMP"
else
  echo "==> shader metallib up to date"
fi

# --- 2. Rust: ferro CLI + ferro.dll-equivalent cdylib -------------------------
echo "==> cargo build ($PROFILE, $TARGET)"
CARGO_PROFILE_FLAG="--release"
if [ "$PROFILE" = "debug" ]; then
  CARGO_PROFILE_FLAG=""
fi
# rustc's aarch64-apple-darwin target links with minos 11.0 by default. Pin 14.0 —
# the product floor — so macOS-14-era APIs (e.g. NSApplication.activate, used by the
# UI per spike/reports/phase0-windowing.md) link strongly and the binaries honestly
# declare the same floor as the bundle plist.
export MACOSX_DEPLOYMENT_TARGET="$MIN_MACOS"
# shellcheck disable=SC2086
cargo build $CARGO_PROFILE_FLAG --target "$TARGET" -p ferro-ffi -p ferro-cli

CLI_BIN="$TARGET_DIR/ferro"
DYLIB_BIN="$TARGET_DIR/libferro.dylib"
[ -f "$CLI_BIN" ] || die "expected cargo output missing: $CLI_BIN"
[ -f "$DYLIB_BIN" ] || die "expected cargo output missing: $DYLIB_BIN"

# --- 3. Info.plist ------------------------------------------------------------
VERSION="$(workspace_version)"
[ -n "$VERSION" ] || die "workspace version not found in Cargo.toml"
mkdir -p "$TARGET_DIR"
PLIST="$TARGET_DIR/Info.plist"
scripts/macos/bundle.sh --emit-plist "$PLIST" --version "$VERSION"

# --- 4. Odin UI ---------------------------------------------------------------
# The plist section is embedded so even the loose dev binary gets correct
# activation/retina policy (spike/reports/phase0-windowing.md section 5); the .app
# bundle carries the same plist in Contents/Info.plist.
echo "==> odin build ui"
ODIN_FLAGS=(build ui "-out:$TARGET_DIR/ferro-ui" "-minimum-os-version:$MIN_MACOS" "-extra-linker-flags:-sectcreate __TEXT __info_plist $PLIST")
if [ "$PROFILE" = "release" ]; then
  # -source-code-locations:filename keeps panic/assert locations meaningful (file name + line) while dropping
  # the absolute build-machine paths the default `normal` mode embeds — a release zip must not leak those.
  # Debug builds keep full paths for clickable error output.
  ODIN_FLAGS+=("-o:speed" "-source-code-locations:filename")
fi
"$ODIN" "${ODIN_FLAGS[@]}"
UI_BIN="$TARGET_DIR/ferro-ui"
[ -f "$UI_BIN" ] || die "expected odin output missing: $UI_BIN"

# --- 5. Bundle ----------------------------------------------------------------
echo "==> assembling ferro.app"
scripts/macos/bundle.sh --ui "$UI_BIN" --cli "$CLI_BIN" --dylib "$DYLIB_BIN" --version "$VERSION" --out "$TARGET_DIR/ferro.app"

echo "==> done"
echo "    CLI:    $CLI_BIN"
echo "    dylib:  $DYLIB_BIN"
echo "    UI:     $UI_BIN"
echo "    bundle: $TARGET_DIR/ferro.app"
