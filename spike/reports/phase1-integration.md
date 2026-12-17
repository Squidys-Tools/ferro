# Phase 1 integration report — merging the five parallel work streams

Date: 2026-12-17. Machine: macOS 26.6.2 arm64 VM, rustc 1.99.0 (`aarch64-apple-darwin` host target).
Branch: `t3/phase1-integration`, base `da47f10`. **Status: complete — every acceptance gate green.**

The five parallel streams were merged in the mandated order, each as its own merge commit:

| # | Merge commit | Stream | Branch merged | Textual conflicts |
|---|--------------|--------|---------------|-------------------|
| 1 | `affe8cb` | Stream 3 (Java runtimes) | `t3/bed2747b` | none — auto-merged |
| 2 | `fe7ce11` | Stream 2 (rules/natives/launch) | `t3/efafd9f5` | none — auto-merged |
| 3 | `ba1e843` | Stream 5 (demo root port) | `t3/255972d9` | core.rs, demo.rs, java_manage.rs, settings.rs, preflight.rs, gc.rs |
| — | `1ca4054` | **pre-1.19 reconciliation** (integration-own commit, see §3) | — | — |
| 4 | `4050a49` | Stream 4 (keychain auth) | `t3/275eb233` | none — auto-merged |
| 5 | `8d40b27` | Stream 6+7 (ffi/cli tail) | `t3/69a7f29f` | auth.rs (1 trivial hunk) |
| — | `8024c01` | **Windows cross-check fix** (integration-own commit, see §5) | — | — |

Stream reports are in-tree: `spike/reports/phase1-stream{2-rules-launch,3-java,4-auth,5-demo,67-ffi-tail}.md`.
Overall diff vs base: 49 files, +4762/−411.

---

## 1. Merge-by-merge conflict inventory and resolutions

### Stream 3 (`affe8cb`) — clean
No textual conflicts. Stream 3 was merged first and its java layout API became canonical without contest.
Post-merge `cargo test -p ferro-core`: 388+ baseline held (reported 399 after stream 5 additions; see below).

### Stream 2 (`fe7ce11`) — clean
No textual conflicts. Rules/natives/launch plumbing (runtime resolution, arm64 natives selection,
`version_support` gate layers) integrated textually with stream 3's layout API because stream 3 had already
routed every consumer through `crate::java::runtime_home`/`runtime_exe`/`cds_dir`.

### Stream 5 (`ba1e843`) — the big one
Six conflicted files, resolved per the doctrine (unify on stream 3's canonical java API, port stream 5's
substance onto it):

- **`core.rs`** — the gate wiring and the `java_overview` demo/real input selection. Resolution: stream 3's
  plumbing kept; stream 5's demo detection injection adapted to the hybrid `DetectionInput` shape (see §2).
- **`demo.rs`** — fixtures and helpers. Resolution: stream 5's realistic macOS shapes — `*.jdk/Contents/Home`
  bundles, Homebrew `Cellar/openjdk/<v>/libexec` roots, **no** impossible arm64 `jre-legacy`/`alpha`/`beta`
  runtime components, `OS_NAME="Darwin"`/`aarch64` release files — combined with stream 3's working
  shell-script `bin/java` binaries (POSIX `validate_custom_java` probes the binary, so stream 5's inert
  fixtures could never survive the custom-Java flow), and stream 3's `cds_dir`/`jspawnhelper` 7-file runtime
  layout so cleanup-test file counts stay truthful. Windows fixtures unchanged per byte/behavior parity:
  flat homes, registry labels, inert exe bytes, all six components.
- **`java_manage.rs`** — detection design (16 hunks, the heart of the integration). Resolution: the hybrid
  documented in §2. Stream 5's provisional `java_manage` layout helpers deleted entirely; all callers use
  `crate::java`.
- **`settings.rs`, `preflight.rs`, `gc.rs`** — verified **byte-identical** to the parent's pre-resolved
  versions in `/tmp/merge-resolved/` before applying (they were: the parent had merged streams 3 and 5 the
  same way the doctrine prescribes). `settings.rs` drops the now-redundant `is_java_executable` gate because
  `validate_custom_java` subsumes it.
- Result: `cargo test -p ferro-core` 399 passed, 0 failed on the merge tree.

### Stream 4 (`4050a49`) — clean
No textual conflicts: the auth secrets backend (keychain-keyed AES-256-GCM, `sys/macos/secrets.rs`, demo
blobs write-gated on `.ferro-demo`) does not overlap java/demo surfaces. Verified end-to-end post-merge:
demo root regenerates with `ferro-demo-secret-v1` blob magic and all 4 demo accounts decrypt and list.
Tests: 408 passed.

### Stream 6+7 (`8d40b27`) — one trivial conflict
**`auth.rs`**, 1 hunk, test-only: both streams had independently fixed the same clippy
`non_octal_unix_permissions` lint (`Permissions::from_mode(0)` → HEAD's `0o000` vs theirs `0o0`).
Resolution: HEAD's `0o000` — same lint fix, zero semantic difference. Everything else (unix-socket
ui-control contract + roundtrip harness, `libferro.dylib` wake validation, launcher-import unix volume
keys, diagnostics strings, installer testutil split) auto-merged. Tests: 416 passed workspace-wide.

---

## 2. The java detection unification decision

Streams 3 and 5 disagreed on how macOS Java detection should be shaped. The integration resolves it as a
hybrid that takes the strong half of each, inside stream 3's canonical plumbing:

- **`DetectionInput.jvm_roots` (stream 5's contribution, kept)**: scan roots are *injected* into
  `detect()` rather than scanned inline by the platform layer, so the real `scan_jvm_root` bundle-walking
  code is exactly what unit tests and demo fixtures exercise. macOS `system_detection_input` feeds
  `/Library/Java/JavaVirtualMachines`, the user `~/Library/Java/JavaVirtualMachines`, and `/opt/homebrew/opt`
  + `/usr/local/opt` `openjdk*` entries as scan roots.
- **`DetectionInput.sourced_homes` (stream 3's contribution, kept)**: `/usr/libexec/java_home -V` reports
  registered JVMs as already-resolved homes; it is genuinely additive coverage (JVMs outside the scan roots)
  and stream 3's canonicalized dedup keys collapse every overlap into one install.
- **Kept from stream 3 unchanged**: canonicalized dedup keys, the `/usr/bin` PATH-entry filter (Apple's
  trampoline is not a Java home), probe-based POSIX `validate_custom_java`, and the structural
  `.jdk`/`Contents` `java_home()` resolution — host-independent, not release-file-dependent, so a broken
  JDK is still reported.
- Windows parity is exact: `system_detection_input` on Windows is env + registry + Program Files vendor
  common roots with empty `jvm_roots`/`sourced_homes`, and demo Windows fixtures (flat homes, registry
  pairs, BellSoft Program Files root) are byte-for-byte the pre-port shapes.

One integration defect was found and fixed here: the stream-5 resolution left **two duplicate
`#[cfg(windows)]` definitions of `system_detection_input`** back to back — a degenerate env-only splice
that silently dropped registry and Program Files detection, plus stream 5's original referencing the
deleted `environment_input()` helper. macOS builds never type-check `cfg(windows)` blocks, so the mistake
was invisible to every macOS gate and caught exactly where it should be: the Windows cross-check.
`8024c01` replaces both with the single canonical definition. This is the canonical example of why the
Windows parity gate exists, and it is recorded as such.

## 3. Pre-1.19 reconciliation — one mechanism, no exemptions

The conflict: stream 2 implemented the Apple-Silicon pre-1.19 refusal as a **metadata-driven** gate with
three layers (best-effort at create/update, blocking preflight problem from cached metadata, authoritative
hard refusal in `prepare`) but exempted demo roots everywhere. Stream 5 had independently documented the
resulting hole — the demo's "Old School" (1.8.9) passed preflight clean — and plugged only the launch
surface with a duplicate ID-parsing refusal (`pre_119_refusal`) inside `demo::launch`.

Resolution per the doctrine (**unify on stream 2's single metadata-driven mechanism; the demo must use it,
not duplicate it**), landed as integration commit `1ca4054`:

- `demo::vanilla_json` synthesizes vanilla metadata that is **truthful** about exactly the two facts the
  gate keys on: the Java component (from the existing component table) and macOS native coverage —
  1.19+/26.x synthesize `natives-macos-arm64` artifacts, everything older the x64-only legacy extraction
  shape. The data mirrors reality; the decision stays entirely in `version_support`.
- `create_instance`/`update_instance`/preflight drop their demo exemptions: real roots use fetched/cached
  metadata (best-effort, fail-open offline), demo roots use the deterministic synthesis.
- `demo::launch` evaluates `check_launchable` on the synthesized metadata as its hard refusal — the exact
  counterpart of `prepare`'s authoritative gate — replacing the duplicate ID parser, which is deleted.
- New tests pin the synthesis truth table (`synthesized_vanilla_metadata_carries_truthful_macos_native_coverage`)
  and the end-to-end demo gate behavior (`demo_instances_hit_the_real_version_gate`, macOS-only).

Outcome, verified by smoke (evidence in §4): creating 1.18.2/1.12.2 in a demo root refuses cleanly with the
shared stream-2 message; `launch` on "Old School" reports the blocking `unsupported_version` preflight
problem — **the hole stream 5 documented is closed** — and `--ignore-checks` still hits the hard refusal,
matching production exactly. One intended UI-facing consequence for the UI stream: the `unsupported_version`
preflight problem id now appears in demo mode too.

## 4. Acceptance gates — evidence

All run on the final tree (`8024c01`, the report's parent) on this machine.

| Gate | Result |
|------|--------|
| `cargo test -p ferro-core` | **416 passed, 0 failed**, 5 ignored (~31 s) |
| `cargo test --workspace` | additionally: ferro-cli 4 + 10 passed, ferro-ffi **5 passed** (incl. the dlopen wake tests `the_dylib_exports_a_working_abi`, `events_signal_the_pipe_and_poll_drains_before_popping`), ui-control roundtrip **4 passed** (incl. `cli_drives_a_control_socket_end_to_end`) — 0 failures anywhere |
| `cargo clippy --workspace` | **0 warnings** |
| `cargo clippy --workspace --tests` | **0 warnings** |
| `cargo check --workspace --target x86_64-pc-windows-gnu` | green, **0 warnings** |
| `cargo check --workspace --target x86_64-pc-windows-gnu --tests` | green, **0 warnings** |

Per-stream test-count progression for the record: stream 5 alone 372, stream 4 alone 383, stream 6+7 alone
384, stream 3 alone 388, stream 2 alone 391 → merged **416** (union plus the integration's own new tests).

**Demo smoke** (root `/private/var/folders/.../T/opencode/integ-demo-final`):
- `ferro demo` generates cleanly: 20 instances, 258 catalog projects, 4 accounts.
- `list` enumerates all 20 instances correctly.
- `create --mc 1.18.2` and `--mc 1.12.2` both refuse: *"Minecraft 1.18.2 can't run natively on this Mac —
  ships only x64 native libraries: its metadata has no natives-macos-arm64 artifacts … Rosetta 2 translation
  is planned for a future ferro version."*
- `create --mc 1.21.11` succeeds.
- `launch old-school` (1.8.9) → blocking `unsupported_version` preflight problem; `--ignore-checks` → the
  same message as a hard refusal.
- `java list` shows the correct merged detection: 6 system installs with truthful labels (JAVA_HOME, PATH,
  JavaVirtualMachines, Homebrew, java_home) and canonicalized dedup.

**Real network launch** (root `.../integ-real-launch`, offline account `Dev` in a debug build):
- `create Smoke --mc 1.21.11`, then `launch smoke --detach`: full real download (4666 game files + 142 java
  runtime files), `launched pid 34571 (full path, prepare 7937 ms, spawn 1 ms)`, exit 0.
- `instances/smoke/logs/game-output.log` contains **`Backend library: LWJGL version 3.3.3+5`** — the game
  booted the real JVM 21 (`java-runtime-delta` extracted into the truthful `jre.bundle/Contents/Home`
  layout), ran Datafixer ("287 Datafixer optimizations took 141 milliseconds"), set up the session and
  initialized LWJGL. The subsequent authlib `Failed to fetch user properties` exception is the expected
  offline-account behavior, and the eventual death at window creation on this VM is stream 2's documented
  boundary, not a defect.
- `stats.json` written (`sessions: 1`).

## 5. Integration commits and the final state

Two commits are integration work beyond the five merges: `1ca4054` (pre-1.19 reconciliation, §3) and
`8024c01` (the Windows cross-check fix, §2 — a repair of the integrator's own stream-5 resolution, found by
the acceptance gates, which is exactly what the gates are for). Both are scoped, tested, and documented in
their commit messages.

**Branch state**: `t3/phase1-integration` at `8024c01` + this report commit. Working tree clean. Nothing
pushed; no PR opened, per the brief. The merged tree is one coherent codebase: a single java detection
design shared honestly between production, tests and the demo root on both platforms; a single
metadata-driven pre-1.19 gate with zero demo exemptions; keychain-backed account secrets; and the ffi/cli
tail (dylib wake, ui-control socket) fully wired — with 416 green core tests, zero clippy warnings on
macOS, and byte-level Windows parity preserved.
