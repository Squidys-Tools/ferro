# Phase 3: end-to-end validation of the macOS port

> **Archive note (added when upstreaming):** the multi-megabyte framebuffer captures this report names (`ui-*.png`, `cap-*.png`, `phase3-evidence/`) were validation ephemera and are stripped from the repository copy; the measurements and verdicts in the tables are the durable record. The small zoom/pixel-faithfulness images survive alongside this file.


Validation pass over the integrated macOS port (post Phase-1 integration), run against the release zip a
user would download plus the build-tree CLI, all on a fresh demo root. Every gate is green:
`cargo test -p ferro-core` 416 passed / 0 failed / 5 ignored, `cargo test -p ferro-cli` 5/5 including the
new stale-socket test, clippy zero warnings, `cargo check --workspace --target x86_64-pc-windows-gnu` green
(Windows parity preserved). Five small bugs/rough edges found and fixed in `f5d597c`; everything else in
this report is measurement, not breakage.

Validation artifacts live in `$TMPDIR/opencode/p3/` (demo roots, extracted zips, captures); all throwaway
roots and test processes were cleaned up afterwards.

## 1. Packaging (`scripts/release-macos.sh` → zip)

| Check | Result | Evidence |
|---|---|---|
| Release build completes | pass | builds Rust core/cli/ffi + Odin UI + bundle + licences + zip, one command |
| Zip assembly deterministic | pass | two consecutive runs produce sha256 `24c8f9e2df15e68356b150984792b37c4550ab2f24f77faa0a65e9511cad3d99` both times. Caveat: same-input rebuild (mtime-clamped zip entries); this is not a from-scratch reproducible-build proof |
| Extraction | pass | `ditto -x -k` extracts clean; no quarantine attribute is applied by archive extraction itself |
| Signature | pass | `codesign --verify --deep --strict ferro.app` OK (adhoc, as designed for the unsigned zip) |
| Dylib install name | pass after fix | was the build-tree absolute path rustc embeds (`$PWD/target/.../deps/libferro.dylib`); now `@rpath/libferro.dylib` via `install_name_tool -id` in `bundle.sh`. Nothing resolves through the id (ferro-ui dlopens by leaf name) so this was hygiene-only |
| Build-machine path leaks | pass after fix | zero `/Users/devin` strings in all three shipped binaries. Odin embedded absolute source paths in `Source_Code_Location` strings (release-only fix: `-source-code-locations:filename` keeps file+line, drops paths); Rust registry-crate panic locations carried `$HOME/.cargo/registry` (release-only fix: `--remap-path-prefix=~/.cargo/registry=/cargo/registry`). Workspace crates were already workspace-relative |
| Minimum macOS | pass | `minos 14.0` on all three Mach-Os |
| Linked libraries | pass | `otool -L` shows only system frameworks/libraries, no Homebrew or build-tree paths |
| CLI inside the bundle | pass | `ferro.app/Contents/MacOS/ferro list` works against the demo root from a neutral cwd |
| UI launches from the extracted zip | pass | launched from a user-like location with a neutral cwd (tests dylib leaf-name resolution), control socket comes up, renders correctly — see cap-final-instances.png |
| README accuracy | pass after rewrite | the original text was wrong in two ways (it claimed a blocked-at-path copy can't be fixed by moving, and assumed plain blocking). Rewritten to the measured behavior in §2; the documented flow (xattr before first open; copy-or-reextract as the escape) was executed end-to-end and works |

## 2. Gatekeeper behavior (measured on macOS 26, assessments enabled)

No documentation exists for the exact unsigned-adhoc-zip matrix, so each cell was measured with a
manually applied `com.apple.quarantine` xattr (browser-style) on the extracted app:

| Scenario | Measured behavior |
|---|---|
| Extract zip with ditto/unzip, open | no quarantine attribute at all — first open is unrestricted |
| Quarantined app opened via `open` | not blocked: runs **translocated** from a randomized read-only `AppTranslocation` path — the degraded mode the README now warns about (breaks anything expecting the app to stay put, e.g. future in-place updates) |
| Quarantined CLI binary executed directly in a terminal | stalls (launch blocked on assessment) |
| `xattr -dr com.apple.quarantine` before first open/assessment | works — this is the documented install step |
| `xattr -dr` **after** first assessment | fails with `Operation not permitted` on **every** file in the copy — the attribute goes sticky, and moving the app does not unstick it |
| `cp -R` the app elsewhere post-assessment | the copy is fresh files with no sticky quarantine — the reliable escape hatch |
| `spctl --assess` | rejects the unsigned app, as expected for an unsigned build |

These measurements are why the README instructs: copy the app where you want it, run `xattr -dr` **before
first open**, and if you already opened it once, copy-or-reextract and de-quarantine the copy.

## 3. CLI surface sweep (release binary, fresh demo root, offline)

All pass unless noted. The demo catalog uses procedural project names — `loom-api` is the iris/sodium
analog most mods depend on; there are no real-world project names.

| Area | Cases exercised | Result |
|---|---|---|
| Versions & loaders | `versions`, `loaders` | pass |
| Create | `create Test --loader fabric` — output now prints `fabric 0.20.1` (was the Rust debug form `Fabric { version: "0.20.1" }`, fixed) | pass after fix |
| Pre-1.19 refusal | `create`/`launch` of old versions refused with the arm64-natives explanation, rc=1 | pass |
| Duplicate name, list sorting | pass |
| Accounts | `account list` (4 demo accounts), `account offline` on demo root | pass |
| Offline-gate on real root | `account offline` on a non-demo root correctly refuses: sign in with Microsoft first; `account login` without a compiled-in client id fails fast with "no Microsoft application id is configured" | pass (graceful) |
| Install dependency chain | installing silent-particles pulls loom-api as a dependency | pass |
| Toggle / remove cascade | disable/enable round-trip; removing a dependency-provider cascades correctly | pass |
| Resource packs & shaders | install a compatible pack (`crisp-fonts`), toggle shaders off/on, remove by filename; incompatible pack correctly refused ("no version for Minecraft 26.3 with this loader"); unknown project errors cleanly (`no demo project …`) | pass |
| `updates` | `updates survival-plus` lists, `--apply` applies; the demo `curseforge-outage` flag file produces the per-source warning instead of an error | pass |
| Cross-source conflict | installing `loom-api-curseforge-build` on Mixed Sources (which has the Modrinth loom-api) is refused with "already installed from Modrinth"; `loom-bridge` (which depends on loom-api) reuses the Modrinth copy instead of duplicating | pass |
| Modpacks | install from catalog, update preview + apply, export `.mrpack`, import roundtrip hash-matched locally; CurseForge `cobble-quest-curseforge.zip` import | pass |
| Blocked-file flow | `hand-delivered` install waits on the watched downloads folder; copying the jar in completes the install; **cancel path verified**: nothing half-installed, staging cleaned | pass |
| Import flows | including external-link approval and refusal paths | pass |
| Java | `java list` (3 Mojang runtimes + 6 system-style JDKs with correct per-source labels), `java repair`, `java remove` | pass |
| `clean` | frees exactly the debris files | pass |
| Settings round-trip | memory/window/jvm-args changes persist | pass (one wart, §6) |
| Preflights (`check`) | crash-test blocks (missing Loom API dependency); memory-hog warns (allocation above physical RAM is a warning by design); custom-java and old-school report correctly (unsupported_version for 1.8.9) | pass |
| Launch | `--detach` and non-detach: `stats.json` sessions/play_seconds increment, `game-output.log` written with the Fabric loader line, crash instance exit code 1 captured; `--verify` strict re-hash launch works (prepare 1869 ms) | pass |
| Delete | refuses without `--yes` (rc=1), deletes with `--yes` | pass |
| Demo regeneration protection | refuses a non-demo non-empty directory (rc=1), never wipes real data | pass |
| Error exit codes | missing instance, refused operations, unknown projects all rc=1 | pass |
| `update` on macOS | quiet, non-erroring deferral as designed (`update status`/`check` rc 0, "up to date", checks run and record state) — see §6 | pass (as designed) |

## 4. Demo launch flow through the UI

Driven like a user through the control socket (`ferro ui --pid` / raw socket JSON), never coordinate
injection:

- `state`/`widgets`/`click`/`focus`/`type`/`key`/`capture` ops all round-trip; double-click and tab
  navigation work.
- Home → Instances navigation renders the card grid with group headers, filters and the details panel
  correctly (cap-instances.png, cap-final-instances.png — the latter from the **extracted release zip**).
- Launching an instance through the UI shows the Running state, the Logs tab follows the live game output
  (cap-running.png, cap-logs.png), and "Game closed" appears after the fake game exits.
- Instance deletion flows were exercised in earlier rounds against the build-tree UI.

## 5. Diagnostics redaction

Tested rigorously with the data root deliberately placed at `/Users/devin/p3-redact-demo` so the username
is embedded in real config values (not vacuous):

- Raw `instance.toml` contains `/Users/devin/p3-redact-demo/demo/system-java/…` — confirmed present.
- `diagnostics` markdown: **zero** occurrences of `devin`; the custom-java path renders as
  `%USERPROFILE%/p3-redact-demo/demo/system-java/library-jvms/temurin-17.jdk/Contents/Home/bin/java`.
- `diagnostics --out` zip bundle: zero occurrences of `devin` across all bundled files; 10 `%USERPROFILE%`
  markers. markdown/json/zip/url output modes all work.

(Note: the redaction marker is the Windows-era `%USERPROFILE%` — a cosmetic cross-platform wart, since on
macOS it stands in for `$HOME`. Functionally correct — no leaks — so left as-is.)

## 6. Known gaps and deferrals (none blocking)

- **Self-update deferred on macOS** (stream-5 design decision). `update status` from the release bundle
  reports: "this install can't update itself: …/MacOS has no ferro-ui.exe, so it can't be updated in
  place." Correct behavior — but the *message* is Windows-shaped (REQUIRED_FILES is the Windows set). The
  check pipeline itself is healthy on macOS: `update check` queries, records state, reports "up to date",
  rc 0. Worth a platform-aware install-detection message when self-update ships.
- **Microsoft sign-in untestable end-to-end** without a real account and a compiled-in client id. The
  empty-id path fails fast and cleanly.
- **Settings memory ceiling wart (pre-existing, cross-platform, not a port regression)**: Memory Hog
  (memory-max 12288 MB over the fake 8 GB RAM) can't be *displayed* via `ferro settings memory-hog` —
  `apply_local` validates the merged config even for a no-change view and errors "maximum memory must be
  between 512 MB and 7168 MB". The ceiling is RAM-minus-1 GB (7168), while preflight separately — and by
  design — treats above-RAM allocation as a warning. The escape hatch works: `settings memory-hog
  --memory-max 4096` succeeds because validation runs post-merge. The error doesn't say the *existing*
  value is the offender. Upstream UX wart, identical on Windows.
- **CLI has no duplicate/logs/saves commands** — those are API/UI-only surfaces. Documented scope, not a
  gap in the port.
- **Pre-1.19 hole in `check`**: `ferro check old-school` passes clean because preflight treats the missing
  arm64 `jre-legacy` as downloadable-at-launch — true on Windows, impossible on macOS. The launch-time
  refusal is the only guard today; stream-3 notes already flag this for the real launch path.
- Zip determinism verified is same-input assembly determinism, not from-scratch reproducible builds.

## 7. Fixes shipped in this pass (`f5d597c`)

1. **Stale control sockets** (`ui_control.rs`): a crashed or `kill -9`'d ferro-ui never unlinks its
   socket, and every ghost counted as a running window forever — discovery now probes connectability and
   skips stale sockets (explicit `--pid` unchanged). New test `stale_sockets_are_not_windows`. Validated
   live: with 5 stale sockets and several live windows from other agents' sessions, discovery now reports
   exactly the live ones.
2. **`create` output**: prints `fabric 0.20.1` instead of the debug form.
3. **Preflight memory text**: "Windows and other apps may become slow" was hard-coded on every platform —
   now platform-neutral, plus doc comments.
4. **`--root` help text**: named only the Windows default data dir — now platform-aware.
5. **Packaging hygiene**: `@rpath` install name, registry-path remap, Odin filename-only source locations,
   and the README rewrite to measured Gatekeeper behavior.

One investigated non-bug: a release-tree `ferro` reported "development build" mid-pass because a plain
`cargo build` (without `FERRO_RELEASE_BUILD`) had overwritten the release artifacts — cargo *does* track
`option_env!` (verified empirically), the binary was simply not the release-script output. The
release-zip binary identifies correctly.

## Verdict

The macOS port is end-to-end coherent: the release zip a user would download installs, de-quarantines,
launches and renders; the entire CLI acceptance surface passes against the demo root offline; the UI is
drivable and correct through the same input paths real input takes; privacy redaction holds even when the
root itself embeds the user's name. The only deliberate gaps are the already-documented self-update
deferral and Microsoft sign-in, plus one pre-existing cross-platform settings-validation wart worth
upstream attention.
