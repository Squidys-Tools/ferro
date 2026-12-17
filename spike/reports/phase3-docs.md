# Phase 3: documentation update for the completed macOS port

Docs-only pass. `AGENTS.md` and `README.md` now describe the launcher as it actually is after the macOS
port landed — Windows x64 + macOS arm64 — instead of the Windows-only state they were written against.
Every claim was taken from the phase0/phase1/phase3 reports in this directory *and then re-verified
against the final code* (several report-era names moved during integration; the reports are the archive
of why, the code is the truth — AGENTS.md now says so explicitly in its scope paragraph).

No code was changed. One commit on the docs branch.

## What changed in AGENTS.md

Structure preserved; the macOS port is woven into the existing sections rather than bolted on as a
separate chapter.

### Scope paragraph

- Now reads Windows (x64) **and macOS (arm64 only, macOS 14+, unsigned/adhoc for now)**.
- Documents the 1.19+ Minecraft version scope on macOS (metadata-driven: versions without
  `natives-macos-arm64` artifacts are cleanly refused), the Rosetta fast-follow as designed-not-v1,
  x86_64/universal out of scope, and the role of `spike/reports/` as the factual basis.

### `crates/core` bullets (all new, in report order)

- **`sys/` platform abstraction** — the facade that replaced `win.rs`; pid+creation-time process identity
  on both OSes, sysctl hardware/OS strings, `open_url`/`recycle`/`stop_inheriting_std_handles`/
  `process_group` mappings. Source: `phase1-core-platform.md`, verified in `crates/core/src/sys/macos/mod.rs`.
- **`fold_key`/`fs/`** — the single funnel for case comparisons, NFD-then-uppercase on macOS,
  `windows_uppercase` as a property of the data, `fold_key_bytes`, `write_atomic`/`normalized_absolute`/
  `O_NOFOLLOW`, `CLASSPATH_SEPARATOR`. Source: `phase1-core-platform.md`, verified in `sys/mod.rs`.
- **`filelock.rs` + `launcher_import` macOS notes** — flock semantics (advisory, per-fd, hence the
  in-process registry), `session.lock` probed with `fcntl(F_GETLK)`, symlink/volume-key/root-alias rules.
- **`sys/macos/secrets.rs`** — the keychain-keyed AES-256-GCM account store and *why `/usr/bin/security`
  subprocesses instead of SecItem* (adhoc cdhash rebinding → unanswerable headless consent dialog),
  argv-mode + 10 s bound rationale, blob format versioning, demo blob, foreign-blob error. Source:
  `phase1-stream4-auth.md`, verified in `secrets.rs`.
- **`version_support.rs`** — the three-layer gate (creation fail-open, preflight blocking check,
  launch hard refusal unaffected by `--ignore-checks`), the id-independent arm64-natives test, demo
  metadata honesty, the Rosetta-ready shape of `rules::Env`, the legacy `"osx"` vocabulary, and the
  ported-but-unreachable 1.13–1.18 extraction. Source: `phase1-stream2-rules-launch.md`, verified in
  `version_support.rs`.
- **`paths.rs`** — new bullet: root resolution order and both OS defaults (`%APPDATA%\ferro`,
  `~/Library/Application Support/ferro`), the no-canonicalization rationale. (Pre-existing behavior,
  previously undocumented in this file.)
- **`java.rs`/`java_manage.rs`** — rewritten around `JavaLayout` as the single source of layout truth:
  `jre.bundle/Contents/Home` vs flat, `bin/java` vs `javaw.exe`/`java.exe`, `lib/server` CDS, executable
  bits from the manifest on install *and* repair, the arm64 component set (no jre-legacy/alpha/beta),
  macOS system-java detection (`.jdk` bundles, `/usr/libexec/java_home -V`, Homebrew, `/usr/bin`
  trampoline skipped, canonicalized dedup keys), probe-based POSIX custom-java validation. Source:
  `phase1-stream3-java.md`, verified in `java.rs`/`java_manage.rs`.
- **Updater** — new sub-bullet documenting the designed-for-but-deferred macOS state: checks run and
  record `update.json`, nothing installs (Windows-keyed `REQUIRED_FILES`/`zip_name()`), what already has
  POSIX counterparts (witness-file handshake, conceptually simpler swap), what doesn't (`probe_staged`,
  `set_display_version`), and the deferred design (`ferro.app/Contents/MacOS` as install root,
  `ferro-<v>-macos-arm64.zip` as the future asset name, no quarantine re-trigger).

### Sibling crates

- **`crates/ffi`** — one cdylib, two filenames; the macOS self-pipe wake object (`FD_CLOEXEC` via fcntl,
  non-blocking writer with EAGAIN-is-success semantics, drain-before-pop ordering in `ferro_poll`,
  deliberate fd leak at destroy). Source: `phase1-stream67-ffi-tail.md`, verified in `crates/ffi`.
- **`crates/cli`** — unix-socket control transport at `$TMPDIR/ferro-ui-<pid>.sock` and client-side
  stale-socket reaping.
- **`crates/installer`/`crates/shaderc`** — what their unix binaries do (explain and exit); payload
  format is platform-neutral. Verified in `crates/installer/src/main.rs`.
- **`crates/sign`** — portable.

### `ui/` section

- Lead bullet: platform split, dual offline-compiled shaders (`shaders.hlsl`/`shaders.metal`), the
  `_windows`/`_darwin` file-suffix convention, `keys.odin` (Windows VK values everywhere; Command = Ctrl).
- New **macOS windowing** bullet: layer-hosting views never get `drawRect`, the render-on-demand manual
  runloop, inline resize/backing renders (free live-resize), the doorbell (coalesced ApplicationDefined
  event, latch cleared **after** the drain, nested-loop reasoning), measured wake latency 0.13–0.57 ms
  and 0.0–0.03 % idle CPU, key/main-status subclass, SIGPIPE ignore. Sources: `phase0-windowing.md`,
  `phase1-ui-integration.md`, verified in `main_darwin.odin`/`ferro_darwin.odin`.
- New **macOS input** bullet: layout-translated letters, ANSI keyCode table, modifier tracking,
  trackpad fractional deltas (÷60, sign normalization), 0x7f→`\b`, `performWindowDragWithEvent`,
  pasteboard drops, NSOpenPanel/NSSavePanel, PNG clipboard images.
- New **menu bar** bullet: the three menus and the paste-only Edit rationale, key-equivalent dispatch
  ordering (items perform actions by injecting the ferro key event), `request_quit` instead of
  `terminate:`, ~0.1–0.24 s measured quit, no quit confirmation, the shared ~10 s teardown explanation,
  Dock-click game-mode restore. Source: `phase3-macos-polish.md`, verified in `menu_darwin.odin`.
- Amended existing bullets instead of duplicating them: window chrome (both platforms), fonts
  (SFNS/Helvetica face 1/SFNSMono+Menlo vs Segoe/Consolas), the file-overview line (new file names +
  timer service), saves (Recycle Bin *or Trash* via `sys::recycle`; CF_DIB vs PNG), `transition.odin`
  (`motion_allowed` per platform), keyboard (why modifiers are tracked, per platform), game mode
  (shared `game_mode_release` drops the GPU device on both; tray vs Dock).
- `theme.odin` bullet now describes both watch mechanisms (Windows change-notification handle vs the
  zero-idle-cost kqueue vnode thread with its 150 ms burst settle).

### Demo data section

- Update fixtures explicitly marked **Windows-only** with the macOS behavior (no fake install, quiet
  checks, "deferred on this platform" errors) — verified in `updater.rs`/`demo.rs` cfg.
- New bullet for the platform-shaped Java fixtures (inert bytes vs working shell scripts, the
  `.jdk`/`jre.bundle` layouts) and the deterministic-key demo `accounts.dat`.
- The stand-in game process corrected for unix (`sh -c "sleep 45"`, crash fixture ~3 s), with the
  update-fails marker marked Windows-only.

### Commands section

- `build-macos.sh` documented fully (Xcode-not-CLT requirement, `MACOSX_DEPLOYMENT_TARGET=14.0`,
  `-minimum-os-version:14.0`, `-sectcreate` plist embedding, `-source-code-locations:filename`,
  per-target output dirs).
- New macOS bundle/release bullet: bundle layout and plist keys, `install_name_tool @rpath`,
  deterministic zip, no-DMG rationale, and the measured Gatekeeper reality (xattr-before-first-open,
  sticky EPERM after assessment, `cp -R` escape, translocation).
- `macos-ci.yml` documented next to `ci.yml` (macos-15, explicit `MACOS_PACKAGES` and *why* — cargo has
  no per-platform default-members).
- Control bullet rewritten: both transports, strict serialization + mid-frame click answers, the
  macOS-only `capture`/`menu`/`oskey` ops (with the exact `menu` action list), the game-mode failure
  contract, and macOS's lack of a `ui-shot.ps1` equivalent (capture op + the Rust harness).
- Odin/test/dev-data/end-to-end bullets carry their macOS variants; the update bullet notes the
  Windows-only state.

### Notes section

- Resize-path bullet split per platform (blt-model swapchain rationale stays Windows; macOS inline
  rendering + drawable starvation pacing added).
- Performance bullet gains the macOS reference numbers.
- New **validation caveats** bullet: everything validated in a VM with no synthetic input/screen
  capture; the precise list of what needs real-hardware verification (trackpad precision scroll, Retina
  backing-scale transitions, multi-monitor, physical wheel, drag&drop, native panels, Cmd+Q, IME).
- New **deferred items** bullet: self-update, Rosetta fast-follow, x86_64/universal, `.mrpack`
  associations, IME — plus the documented pre-1.19 `ferro check` hole.
- `win::stop_inheriting_std_handles` corrected to `sys::stop_inheriting_std_handles` (name moved in the
  port), CDS archive dir per platform.

## What changed in README.md

Minimal, user-facing only:

- Tagline: Windows x64 **and** macOS Apple Silicon (Metal mentioned).
- Supported section gains the 1.19+ macOS version note.
- Install: the macOS zip entry with the exact quarantine instructions (xattr before first open,
  right-click-Open alternative, `cp -R` escape after first assessment) mirroring the zip's README.txt,
  plus a line that in-app updates are Windows-only for now.
- Build from source: macOS prerequisites and `./build-macos.sh` next to the Windows instructions.

## Report-vs-code inconsistencies found while verifying

Recorded here per the brief; **none of them are fixed** — docs were written to the code, and these are
for whoever owns the code next.

1. **`LOCAL_PEERCRED` verification missing in the shipped macOS control server.**
   `phase1-stream67-ffi-tail.md`'s settled contract says the UI server must verify
   `getsockopt(LOCAL_PEERCRED)` on accepted connections (uid must match). The Rust reference harness
   `crates/cli/tests/ui_harness/mod.rs` implements exactly that. The shipped implementation
   `ui/control_darwin.odin` has **no peer verification at all** — its only protection is that the socket
   lives in the per-user `$TMPDIR`. (On macOS `TMPDIR` is mode-0700 per user, so the practical exposure
   is limited to same-user processes — which is most of what a unix socket protects against anyway; but
   the documented contract and the harness disagree with the product.) Either the report's contract was
   silently narrowed or this is an unimplemented hardening step.
2. **`THEME_WATCH_TIMER` is dead on both platforms, with stale comments.** `ui/app.odin` line ~294 still
   comments "macOS only: the theme-folder mtime poll (Windows has a directory watch instead)" and
   `ui/app.odin` line ~20 comments the theme-watch field as "unused on macOS (mtime poll)". In truth the
   mtime poll never shipped: the phase-1 integration replaced it with the kqueue thread *before* landing,
   so the timer id is never armed anywhere — Windows uses `FindFirstChangeNotification`, macOS the kqueue
   thread. The constant, its `timer_fired` arm, and both comments are vestigial. Cosmetic.
3. **`macos-ci.yml`'s comment overstates the mechanism**: "The workspace excludes crates/installer and
   crates/shaderc on macOS". `Cargo.toml` has no such conditional — all six crates are members on every
   platform and both crates *do* compile on macOS as explainer stubs (indeed `cargo test --workspace`
   passes 439 there, which requires compiling them). The exclusion is purely the workflow's own
   `MACOS_PACKAGES` list. Harmless comment inaccuracy, but it invites a future reader to believe cargo
   does something it doesn't.
4. **`zip_name()` has no platform cfg at all** — `crates/core/src/self_update.rs` hardcodes
   `ferro-<v>-windows-x64.zip` unconditionally. This is consistent with the deferral design (and is now
   documented as such in AGENTS.md), but it means a future macOS self-update stream must touch the asset
   naming in exactly one place; flagging it here so it reads as a deliberate seam rather than an
   oversight.
5. **Superseded punch-list entries in `phase1-ui-integration.md` §7** ("app menu bar", "verify Cmd+Q on
   hardware", "control-socket race fix") — these were written before `phase3-macos-polish.md` shipped the
   custom menu and the ordering work. Not an error in either report (they're dated), noted only so future
   readers don't implement the already-implemented.
6. Pre-existing, already documented in `phase3-e2e-validation.md` §6, so not re-counted as findings here:
   the `%USERPROFILE%` redaction marker standing in for `$HOME` on macOS (cosmetic), the pre-1.19
   `ferro check` hole, and the Memory Hog settings-validation wart. AGENTS.md now carries the first two
   where relevant.

## Verification method

Every macOS claim in the new text was checked against the shipped code during this pass, not just copied
from reports: `sys/macos/mod.rs`, `sys/macos/secrets.rs`, `version_support.rs`, `java.rs`,
`java_manage.rs`, `filelock.rs`, `paths.rs`, `self_update.rs`/`updater.rs` cfg sites, `demo.rs` cfg sites,
`build-macos.sh`, `scripts/release-macos.sh`, `scripts/macos/bundle.sh` + `Info.plist.in`,
`.github/workflows/macos-ci.yml`, and the full set of `ui/*_{windows,darwin}.odin` files plus
`control.odin`, `menu_darwin.odin`, `app.odin`, `events.odin`. Where a report and the code disagreed in
detail (names that moved: `win.rs` → `sys/`, `main.odin` → `main_{windows,darwin}.odin`,
`extended_path` → `normalized_absolute`), the code won.
