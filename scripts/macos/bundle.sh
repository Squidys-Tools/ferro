#!/bin/bash
# Assembles ferro.app from the three macOS binaries and adhoc-signs it.
#
# Layout (mirrors the Windows loose-file layout one level down):
#   ferro.app/Contents/Info.plist
#   ferro.app/Contents/MacOS/ferro-ui        app executable, CFBundleExecutable
#   ferro.app/Contents/MacOS/ferro           CLI
#   ferro.app/Contents/MacOS/libferro.dylib  core, dlopen'd by ferro-ui
#   ferro.app/Contents/Resources/ferro.icns  icon (when present)
#
# The dylib deliberately sits in MacOS/ next to ferro-ui rather than in
# Frameworks/: ferro-ui locates it relative to its own executable exactly like
# the Windows build locates ferro.dll, and the self-update design treats the
# install as a flat folder of files (spike/reports/phase0-core-scan.md section 11).
#
# Usage:
#   bundle.sh --ui <ferro-ui> --cli <ferro> --dylib <libferro.dylib> --version <v> [--out <ferro.app>] [--icns <ferro.icns>]
#   bundle.sh --emit-plist <path> --version <v>     write just the Info.plist and exit
set -euo pipefail

die() { echo "bundle.sh: error: $*" >&2; exit 1; }
warn() { echo "bundle.sh: warning: $*" >&2; }

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PLIST_TEMPLATE="$SCRIPT_DIR/Info.plist.in"
DEFAULT_ICNS="$SCRIPT_DIR/ferro.icns"

UI=""
CLI=""
DYLIB=""
VERSION=""
OUT="ferro.app"
ICNS=""
EMIT_PLIST=""

while [ $# -gt 0 ]; do
  case "$1" in
    --ui) UI="$2"; shift 2 ;;
    --cli) CLI="$2"; shift 2 ;;
    --dylib) DYLIB="$2"; shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --icns) ICNS="$2"; shift 2 ;;
    --emit-plist) EMIT_PLIST="$2"; shift 2 ;;
    *) die "unknown argument: $1" ;;
  esac
done

[ -n "$VERSION" ] || die "--version is required"
[ -f "$PLIST_TEMPLATE" ] || die "missing $PLIST_TEMPLATE"

write_plist() {
  # @VERSION@ is the only substitution; versions come from Cargo.toml so they cannot contain XML metacharacters.
  sed "s/@VERSION@/$VERSION/g" "$PLIST_TEMPLATE" > "$1"
  plutil -lint "$1" > /dev/null || die "generated Info.plist failed plutil -lint"
}

if [ -n "$EMIT_PLIST" ]; then
  mkdir -p "$(dirname "$EMIT_PLIST")"
  write_plist "$EMIT_PLIST"
  exit 0
fi

[ -n "$UI" ] || die "--ui is required"
[ -n "$CLI" ] || die "--cli is required"
[ -n "$DYLIB" ] || die "--dylib is required"
for f in "$UI" "$CLI" "$DYLIB"; do
  [ -f "$f" ] || die "missing input: $f"
done
if [ -z "$ICNS" ] && [ -f "$DEFAULT_ICNS" ]; then
  ICNS="$DEFAULT_ICNS"
fi

# The port is arm64-only: refuse x86_64 or universal slices here rather than shipping a broken bundle.
check_arm64() {
  local info
  info="$(lipo -info "$1" 2>/dev/null)" || die "lipo cannot read $1"
  case "$info" in
    *x86_64*|*i386*) die "$1 contains an Intel slice ($info); the macOS port is arm64-only" ;;
    *arm64*) ;;
    *) die "$1 is not an arm64 Mach-O ($info)" ;;
  esac
}
check_arm64 "$UI"
check_arm64 "$CLI"
check_arm64 "$DYLIB"

# Idempotent assembly: build in a fresh staging bundle and swap it into place, so a
# half-written bundle never sits at the output path.
case "$OUT" in
  *.app) ;;
  *) die "--out must end in .app (got: $OUT)" ;;
esac
OUTDIR="$(dirname "$OUT")"
mkdir -p "$OUTDIR"
STAGE="$OUTDIR/.bundle-stage.$$.app"
trap 'rm -rf "$STAGE"' EXIT

mkdir -p "$STAGE/Contents/MacOS" "$STAGE/Contents/Resources"
cp "$UI" "$STAGE/Contents/MacOS/ferro-ui"
cp "$CLI" "$STAGE/Contents/MacOS/ferro"
cp "$DYLIB" "$STAGE/Contents/MacOS/libferro.dylib"
chmod 755 "$STAGE/Contents/MacOS/ferro-ui" "$STAGE/Contents/MacOS/ferro" "$STAGE/Contents/MacOS/libferro.dylib"

# rustc names the cdylib after its build-tree path ($PWD/target/.../deps/libferro.dylib), which leaks the
# build machine's layout into the shipped bundle (otool -D) and would mislead anything that ever links
# against it. Nothing resolves the dylib through its install name — ferro-ui dlopens it by leaf name next to
# itself — so rewriting the id is safe; the re-sign below reseals the modified Mach-O.
install_name_tool -id "@rpath/libferro.dylib" "$STAGE/Contents/MacOS/libferro.dylib" || die "install_name_tool failed on libferro.dylib"
write_plist "$STAGE/Contents/Info.plist"
if [ -n "$ICNS" ]; then
  cp "$ICNS" "$STAGE/Contents/Resources/ferro.icns"
else
  warn "no .icns found (looked for $DEFAULT_ICNS); the bundle gets the generic app icon"
fi

# Adhoc signing. arm64 Mach-Os already carry a linker adhoc signature, but copying can
# invalidate it and the bundle as a whole needs its own seal anyway; re-sign everything
# bottom-up (innermost first, bundle last). Unsigned distribution means this is as far as
# signing ever goes: there is no Developer ID and no notarization.
for macho in "$STAGE/Contents/MacOS/libferro.dylib" "$STAGE/Contents/MacOS/ferro" "$STAGE/Contents/MacOS/ferro-ui" "$STAGE"; do
  codesign --force --sign - "$macho" > /dev/null 2>&1 || die "adhoc codesign failed for $macho"
  codesign --verify "$macho" || die "codesign --verify failed for $macho"
done

# Swap into place.
rm -rf "$OUT"
mv "$STAGE" "$OUT"
trap - EXIT
echo "bundle.sh: wrote $OUT"
