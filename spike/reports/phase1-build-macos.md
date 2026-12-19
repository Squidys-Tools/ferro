# Phase 1 report — build, packaging and CI scaffolding for the macOS port

Stream: build/packaging/CI (Wave 1, smallest stream). Date: 2026-12-16.
Machine: macOS 26.6.2 arm64 VM, Odin dev-2026-12, rust 1.99.0, full Xcode.

**Status: the scaffolding is complete and every stage is validated end-to-end
with real Mach-O binaries.** The full pipeline cannot yet produce a real ferro.app
because the ffi crate (2 remaining `windows_sys` errors) and the UI (Win32
throughout, port not started) were in-flight in parallel while this was written —
the exact re-run steps once they land are in "Re-run checklist" at the bottom.

---

## What was built

| file | what it is |
|---|---|
| `build-macos.sh` | one-command macOS build, the equivalent of `build.ps1`: shader metallib → cargo → odin → ferro.app |
| `scripts/release-macos.sh` | release packaging, mirrors `scripts/release.ps1`: build + licenses + README + deterministic zip into `dist/` |
| `scripts/macos/bundle.sh` | ferro.app assembly: layout, plist substitution, arm64-only enforcement, adhoc signing, verification, idempotent swap |
| `scripts/macos/Info.plist.in` | the bundle plist template (`@VERSION@` substituted) |
| `scripts/macos/zip_release.py` | deterministic zip writer (sorted entries, clamped timestamps, unix modes preserved) |
| `scripts/macos/make_icns.sh` | regenerates `scripts/macos/ferro.icns` from the existing icon geometry |
| `scripts/macos/ferro.icns` | committed app icon (10-slot iconset, rendered with the same resvg pipeline as the .ico) |
| `.github/workflows/macos-ci.yml` | additive macOS CI workflow (macos-15 arm64 runner); `ci.yml` untouched |

Also in the owned fileset: `spike/macos/integrated/` — the integration validation
harness (windowing spike + Metal renderer merged in ferro's real architecture
shape: custom chrome, manual runloop, coalesced doorbell, render-on-demand inside
drawRect). It `#load`s `.generated/shaders.metallib` — the exact offline-shader
contract `build-macos.sh` produces for the real UI — and `./integrated selftest`
script-validates clicks, keys, fractional scroll, resize repaints, miniaturize and
the close button, logging frame counts (`0 unexpected drawRects` on a clean run).
This is the window-opening binary behind the bundle-launch evidence below.

Nothing outside the owned fileset was modified. `scripts/__pycache__` cleanup:
the licence generator import sets `sys.dont_write_bytecode` so it can never litter.

## Commands

```sh
./build-macos.sh                 # release: shaders + cargo + odin + ferro.app
./build-macos.sh --debug         # faster dev loop
scripts/release-macos.sh         # dist/ferro-<version>-macos-arm64.zip
scripts/macos/make_icns.sh       # only when generate_icon.py geometry changes
```

Outputs land in `target/aarch64-apple-darwin/{release,debug}/`:
`ferro` (CLI), `libferro.dylib` (core cdylib), `ferro-ui` (loose dev binary,
plist embedded), `ferro.app` (signed bundle). Using the explicit `--target`
directory is deliberate: it keeps host-arch and cross builds from colliding and
matches what CI does.

## Validated — evidence

Every validation used real Mach-O binaries: the spike Metal demo (real Odin/Metal
arm64 binary) as the ferro-ui stand-in plus clang-built arm64 exe/dylib stand-ins
for the CLI/core. The exact `build-macos.sh` sequencing was additionally validated
end-to-end with injected cargo/odin shims capturing real argv.

1. **Shader pipeline** — `xcrun metal -std=metal3.1 -mmacosx-version-min=14.0 -c` +
   `xcrun metallib` compiles `spike/macos/gfx/shaders.metal` into
   `ui/.generated/shaders.metallib`; the bitcode carries `air64_v26-apple-macosx14.0.0`
   (deployment target embedded). Recompiling in a fresh dir is **byte-for-byte
   identical** (sha256 `42aee693…d16c9` both times). Freshness tracking uses a
   `shaders.metallib.source` stamp file so the fallback→real switchover of
   `ui/shaders.metal` can never leave stale spike bytecode in place regardless of
   checkout mtimes.
2. **Odin flags** — the exact invocation `odin build ui -out:… -minimum-os-version:14.0
   "-extra-linker-flags:-sectcreate __TEXT __info_plist <plist>" -o:speed` compiles
   the spike demo package (warnings only); the binary carries `LC_BUILD_VERSION
   minos 14.0` and the embedded plist parses back out of `__TEXT,__info_plist`.
   argv shape verified literally (single argument for `-extra-linker-flags:…`).
3. **Bundle assembly** — layout, `plutil -lint` pass, `lipo` arch enforcement
   (an x86_64 stand-in is rejected with a clear error and no partial bundle left
   behind), adhoc `codesign` + `--verify` on every Mach-O and the bundle
   (`flags=0x2(adhoc)`, `Signature=adhoc`, `Identifier=dev.ferro.launcher`).
   Re-running over an existing bundle is idempotent (staged swap, no half states).
   Icon lands in `Contents/Resources/ferro.icns`; the icns itself round-trips and
   renders the correct ferro mark (checked the extracted 1024px representation).
4. **The unsigned bundle actually launches** — both ways:
   - direct exec `ferro.app/Contents/MacOS/ferro-ui` → window opens, Metal renders,
     framebuffer dump written, clean exit 0;
   - `open ferro.app` (LaunchServices) → same result. No signing identity needed;
     adhoc is sufficient to run, exactly as the spike predicted.
5. **Zip determinism** — two runs over the same tree with different file mtimes
   produce byte-identical zips (`shasum` equal). Timestamps clamp to the zip epoch
   (or `SOURCE_DATE_EPOCH` when set, verified), entries sorted, unix modes carried
   in `external_attr`: extracted with both `unzip` and `ditto -x -k` (what Finder
   uses), `ferro`/`ferro-ui`/`libferro.dylib` keep their exec bits and run.
   The zip embeds no extended attributes (extra field len 0), so no quarantine or
   other xattrs leak into the archive. Symlinks (file- and directory-level) are
   archived as symlink entries rather than silently dropped — defence in depth;
   the constructed bundle is symlink-free today.
6. **Signature survives the full distribution path** — bundle assembled from the
   **real cargo-built CLI** (plus stand-in UI/dylib), stage-copied with `cp -R`,
   zipped, extracted with `ditto -x -k`: `codesign --verify` passes on the bundle
   AND the nested CLI, `codesign --verify --deep --strict` passes, and the
   extracted bundled CLI executes (`ferro 0.1.0`). Zip layout confirmed:
   `ferro.app`, `LICENSE`, `README.txt`, `licenses/` at the root.
7. **Quarantine behaviour** (matters for the README) — a zip-extracted copy with no
   quarantine runs fine both ways. A browser-style quarantine xattr makes
   LaunchServices refuse to open it. `xattr -dr com.apple.quarantine` **works if
   done before the first open attempt** (rc 0, app runs after) but is **refused
   with EPERM after Gatekeeper has assessed the copy at that path** — the
   assessment makes quarantine sticky, and the copy must be moved or re-extracted.
   The zip README therefore tells users to de-quarantine before the first
   double-click. (Right-click → Open was not automatable on this VM; it's the
   documented Apple path and noted as the alternative.)
8. **Licence inventory** — `scripts/generate_licenses.py` run with its one
   hardcoded Windows triple monkeypatched to `aarch64-apple-darwin` (inside
   `release-macos.sh`): **164 crates**, `trash` and `libc` present, **zero
   windows crates** — the macOS dependency closure is correct. One practical
   wrinkle handled: the generator expects a release-tarball Odin layout (LICENSE
   at `odin root`); brew puts LICENSE one level up, so the script assembles a
   symlink farm in that case. CI extracts the real tarball where it works
   unmodified (validated: downloaded `odin-macos-arm64-dev-2026-12.tar.gz`,
   extracted, binary compiles a hello-world, LICENSE+stb present at root; note
   `odin root` prints no trailing newline — cosmetic).
9. **Real cargo artifacts** — once the core worker's stream 1 landed mid-session:
   `cargo build --release --target aarch64-apple-darwin -p ferro-cli` succeeds and
   the binary is correct arm64 (`lipo`). `ferro --version`/`--help`/`demo`/`versions`
   all execute. A bundle assembled from this real CLI + stand-in dylib/UI passes
   `codesign --verify` and the bundled CLI runs. **Deployment-target finding**:
   rustc links aarch64-apple-darwin binaries with minos **11.0** by default —
   `build-macos.sh` now exports `MACOSX_DEPLOYMENT_TARGET=14.0` so every artifact
   honestly carries the product floor (verified: `otool` shows minos 14.0 after
   the fix and the binary still runs).
10. **Static checks** — `shellcheck` clean on all four shell scripts;
   `actionlint` clean on `macos-ci.yml` (one YAML-quoting bug found and fixed
   by this — the CLI smoke step needed a block scalar).

## Decisions

### Ship shape: `ferro.app` zip only, no loose-binary zip, no DMG

- **.app in a zip is the single artifact.** The scan's self-update analysis
  (phase0-core-scan.md §11) says the swapper expects "a folder of loose files" and
  that "a zip of loose binaries maps fine to a macOS portable layout; an .app adds
  nesting but is still just a directory rename." `ferro.app/Contents/MacOS/` **is**
  that flat folder: `ferro-ui`, `ferro`, `libferro.dylib` side by side, exactly
  mirroring the Windows install folder. So the future updater needs no second
  artifact shape: it stages the same zip it already validates, and the swap is
  one directory-level rename deeper. Shipping both shapes would double the matrix
  for zero user benefit.
- **The dylib lives in `Contents/MacOS/`, not `Contents/Frameworks/`.** ferro-ui
  locates the core next to its own executable, same as Windows ferro.dll. The
  install-detection port can keep its flat-fileset mental model.
- **No DMG.** A DMG buys a prettier first-run drag experience but is
  non-deterministic to build (hdiutil embeds timestamps/UUIDs) and can't be the
  updater's artifact anyway. One zip serves both distribution and future
  self-update (`ferro-<v>-macos-arm64.zip`, the name the scan already anticipates).
  DMG can be revisited as a pure marketing layer later; nothing about it affects
  the updater design.
- **Zip contains `ferro.app` + LICENSE/README.txt/licenses/ at the root** — same
  user-facing shape as the Windows zip (which also carries a README.txt; the
  macOS install-detection port keys off `.ferro-install.json`/bundle layout
  instead, per the scan).
- **Adhoc signing** (`codesign --sign -`), validated as what actually launches.
  arm64 requires a signature and the linker already adhoc-signs; the bundle step
  re-signs bottom-up because copying invalidates nothing but sealing the bundle
  gives `codesign --verify` something meaningful to check, and LaunchServices is
  happier with a sealed bundle. Unsigned means exactly that: no Developer ID, no
  notarization, no hardened runtime — documented in the zip README with the
  validated de-quarantine instructions.
- **`CFBundleIdentifier` = `dev.ferro.launcher`** — invented for this port (no
  established domain), consistent with the spike's `dev.ferro.spike.*`; cheap to
  rename pre-release, flagged in the punch-list as a decision to confirm.
- **No file associations / URL types in the plist.** `.mrpack` handling on macOS
  needs UI-side open-event handling that doesn't exist yet; declaring types now
  would advertise a broken feature. Punch-listed.
- **Plist keys**: `NSHighResolutionCapable` true (retina — the whole point of
  bundling per the windowing spike), `LSMinimumSystemVersion` 14.0,
  `NSPrincipalClass` NSApplication, `LSApplicationCategoryType` games. The same
  plist is embedded into the loose dev binary with `-sectcreate` so even
  unbundled dev runs get correct activation/retina policy.
- **Runner: `macos-15`** (arm64, stable label; `macos-latest` is macos-26 now but
  moves; building on the older image is closer to our macOS 14 floor and the
  image stays until late 2027). Deployment targeting is explicit everywhere
  (`-mmacosx-version-min=14.0`, `-minimum-os-version:14.0`) so SDK drift can't
  silently raise the floor.
- **macOS CI uses an explicit cargo package list** (`-p ferro-core -p ferro-ffi
  -p ferro-cli -p ferro-sign`) — `crates/installer` and `crates/shaderc` are
  Windows-only by design and cargo has no per-platform default-members. Clippy,
  tests and build all use the same list via `MACOS_PACKAGES`.

## Current state of the real build (parallel-work blockers)

`build-macos.sh` is correct-by-construction and every stage was validated as
described, including with **real cargo artifacts**. State as this report was
finalized (the core worker was landing streams live during the session):

- **ferro-core: builds green** for `aarch64-apple-darwin` (0 errors; was 48 at
  session start). Two trivial clippy lints remain in `crates/core/src/fs/unix.rs`
  and `crates/core/src/paths.rs` (`redundant_closure`, `needless_return`) —
  they'll fail `-D warnings` until the core worker sweeps; not mine to fix.
- **ferro-cli: builds and RUNS on macOS** — `target/aarch64-apple-darwin/release/ferro
  --version` prints `ferro 0.1.0`, `--help` works, `ferro demo` generates the demo
  root (correctly erroring at the unimplemented stream-4 keychain step — proof the
  port's error paths are honest), `ferro versions` lists versions. `minos 14.0`
  after the `MACOSX_DEPLOYMENT_TARGET` fix (rustc defaults aarch64-apple-darwin
  to 11.0 — pinning matters for API linkage, see the comment in build-macos.sh).
  The CLI inside an assembled bundle runs too (`Contents/MacOS/ferro --version` ✓,
  bundle `codesign --verify` ✓).
- **ferro-ffi: blocked by stream 6, not by this stream** — `crates/ffi/src/lib.rs`
  still imports `windows_sys` unconditionally (the Cargo.toml side is already
  cfg-gated): 2 errors (`use windows_sys::Win32::Foundation::HANDLE` and
  `CreateEventW/SetEvent`). Until the pipe-fd wait-handle port lands there is no
  libferro.dylib, so the real end-to-end `build-macos.sh` stops at the cargo step.
  Exactly one file to fix; the scan specifies how (§9, self-pipe fd).
- **ferro-core lib tests: 24 compile errors** — the test helpers are Windows-shaped
  (`taskkill` etc. per scan §2); expected, the core worker owns them. `cargo test`
  in CI will be red until then.
- **odin step: blocked by the UI stream** — `odin build ui` and `odin test ui` fail
  before codegen because the UI package is Win32 throughout (`win.WM_APP`,
  `win.HDROP` undeclared) **and** `ui/gfx.odin` `#load`s the Windows shader blobs
  `ui/.generated/vs.bin|ps.bin` at compile time. Nothing in my scaffolding can or
  should fix that.
- **shader step: already correct** — `ui/shaders.metal` doesn't exist yet (UI
  worker's file); the script falls back to `spike/macos/gfx/shaders.metal` with a
  loud warning. Since the twin is line-faithful, `ui/.generated/shaders.metallib`
  is already the right content for the UI's `#load`, and the source-stamp logic
  guarantees a rebuild the moment the real `ui/shaders.metal` appears.

## Re-run checklist once the other streams land

1. `rm -rf ui/.generated target/aarch64-apple-darwin` (clean fallback artifacts)
2. `./build-macos.sh` — expect: cargo green, shader compiled from the **real**
   `ui/shaders.metal` (warning gone), odin green, bundle signed. Verify with
   `otool -l target/aarch64-apple-darwin/release/ferro-ui | grep -A3 LC_BUILD_VERSION`
   (minos 14.0) and `codesign --verify …/ferro.app`.
3. `target/aarch64-apple-darwin/release/ferro --version` — CLI smoke.
4. `open target/aarch64-apple-darwin/release/ferro.app` — the real UI in a window.
   If ferro-ui dlopen's libferro.dylib: confirm it resolves next to the
   executable inside the bundle (the layout already matches the Windows
   ferro.dll-next-to-exe model).
5. `cargo test -p ferro-core -p ferro-ffi -p ferro-cli -p ferro-sign --target aarch64-apple-darwin`
   and the same for clippy — the exact CI commands.
6. `odin test ui -out:target/odin-tests.exe` — the CI UI-test step.
7. `scripts/release-macos.sh` — expect `dist/ferro-<v>-macos-arm64.zip` +
   sha256; unzip to a scratch dir, `open` the app, confirm it runs.
8. Only then is a real GitHub Actions run meaningful: push the branch and read
   `gh run list --repo Squidys-Tools/ferro` for the `CI (macOS)` workflow.
   Until steps 2–7 pass locally the workflow is expected-red.

## Needed changes outside my fileset (for the parent/other workers)

1. **`scripts/generate_licenses.py`**: add a `--target` flag (it hardcodes
   `TARGET = "x86_64-pc-windows-gnu"`). `release-macos.sh` currently monkeypatches
   the constant — works, validated, but it's a hack living in a release script.
2. **`Cargo.lock`**: was out of sync with the workspace during the core worker's
   landing (it resolved since). The licences step runs cargo with `--locked` —
   if the lockfile ever drifts again the release script fails there first.
3. **`t3.json`**: macOS devs will want `Run`/`Build` entries pointing at
   `build-macos.sh` — t3.json is shared and Windows-owned, so I didn't touch it.
4. **UI worker**: `ui/gfx.odin`'s shader `#load` should key off the platform —
   `ui/.generated/shaders.metallib` on macOS, `vs.bin`/`ps.bin` on Windows. The
   metallib at that path already exists and is correct. Also: ferro-ui should
   dlopen `libferro.dylib` next to its own executable (that's where the bundle
   puts it).
5. **Core worker / self-update stream**: the asset name
   `ferro-<v>-macos-arm64.zip` is now real — `self_update`'s `installable()`
   matching will need to accept it when the updater port happens, and install
   detection should treat `ferro.app/Contents/MacOS` as the install root.
6. **CI secrets**: `CURSEFORGE_API_KEY`/`MSA_CLIENT_ID` are read by
   `macos-ci.yml` exactly like the Windows job — nothing to configure, but fork
   PRs will build without CurseForge/MSA as designed.
7. **`.mrpack` document type + open-event handling**: punch-listed for the UI
   stream; the plist is ready to grow `CFBundleDocumentTypes` when that exists.
8. **`CFBundleIdentifier`**: confirm `dev.ferro.launcher` or pick the final id
   before the first tagged macOS release (renaming later orphans TCC/Keychain
   identity).

## Known limitations

- Everything retina/windowing-related remains correct-by-construction only — this
  VM is 1x (per the phase-0 reports). Nothing in the build scaffolding depends on
  it beyond the plist keys, which are right.
- Binary-level reproducibility (bit-identical Rust/Odin outputs) is out of scope;
  the zip layer is byte-deterministic given identical inputs.
- The `macos-ci.yml` workflow is expected-red on GitHub until the core+UI streams
  land; it was validated by running every step locally in sequence, not by a real
  Actions run (impossible locally).
