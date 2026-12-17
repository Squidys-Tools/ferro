# Phase 1 report — Stream 3: Java (macOS port)

Stream: **Stream 3 (Java)** per `spike/reports/phase0-core-scan.md` §4 and the Wave-1 punch-list.
Date: 2026-12-16. Machine: macOS 26.6.2 arm64 VM, rustc 1.99.0 (`aarch64-apple-darwin` host target).
Branch: `t3/bed2747b` (worktree of the macos-port integration branch).

**Status: complete.** All seven deliverables landed. Every mac-os-arm64 runtime component (gamma/17,
delta/21, epsilon/25) downloads from Mojang for real, extracts into the correct `jre.bundle` layout with
working execute bits, runs (`-version` and a compiled-and-run `Hello.java`), generates its CDS archive in
`lib/server` through ferro's own wiring, and a full vanilla launch boots the real JVM — dying only at LWJGL
natives selection, which is exactly stream 2's boundary. Windows parity is green (`cargo check` **and**
`cargo build` for `x86_64-pc-windows-gnu`, warnings == 0 everywhere, tests-compile included).

---

## Acceptance matrix — exact commands and results

Workspace root: `/Users/devin/.t3/worktrees/ferro/t3-bed2747b-acf4dc5cc8546d0a`.
Scratch root: `.verify/java-accept` (worktree-local, gitignored). An earlier scratch root under
`$TMPDIR/opencode` was wiped by external tmp cleaning mid-session; evidence was re-captured here.
`./target/debug/ferro` is the debug CLI.

| # | acceptance item | command | result |
|---|---|---|---|
| 1 | system Java detection, real machine | `ferro --root $R java list` | `Homebrew  Java 17.0.20.1  java_home  /opt/homebrew/Cellar/openjdk@17/17.0.20.1/libexec/openjdk.jdk/Contents/Home/bin/java` — **one** install, deduplicated although `java_home -V`, the `/Library/Java` symlink and the brew `opt` symlink all spell it differently |
| 2 | delta (21) download through ferro | `ferro --root $R java repair java-runtime-delta` | `repaired java-runtime-delta`, 142 files, 4.4 s |
| 3 | layout correct | `ls $R/runtimes/java-runtime-delta` | `jre.bundle` at top level, everything inside `jre.bundle/Contents/Home` |
| 4 | execute bits | `stat -f "%Sp" …/bin/java …/lib/jspawnhelper …/lib/server/libjvm.dylib` | `-rwxr-xr-x`, `-rwxr-xr-x`, `-rw-r--r--` — executables exactly the manifest's `executable:true` set (all 30 `bin/*` + `lib/jspawnhelper`), data files plain |
| 5 | runtime runs | `…/bin/java -version` | `openjdk version "21.0.13.1" 2026-11-17 LTS` / Microsoft build, aarch64 |
| 6 | single-file java program | `java Hello.java` (source-file mode, JDK 11+) | `hello from aarch64 java 21.0.13.1` (also re-run on gamma: `hello from aarch64 java 17.0.21.1`) |
| 7 | full launch path, vanilla 1.21.1 | `ferro --root $R create Smoke --mc 1.21.1` + `ferro --root $R account offline Dev` + `ferro --root $R launch smoke --detach` | `launched pid … (full path, prepare 11600 ms, spawn 2 ms)` — metadata + 3962 game files + runtime fast-path reuse + `optimizing java 1/1` |
| 8 | CDS archive, Java 21 | `ls …/lib/server/` | `classes.jsa` 14 598 144 bytes next to `libjvm.dylib`/`libjsig.dylib` — the ferro-generated base archive in the POSIX location |
| 9 | plan contents | `python3` read of `launch-plan.json` | `java: …/runtimes/java-runtime-delta/jre.bundle/Contents/Home/bin/java`, `java_major: 21`, `main_class: net.minecraft.client.main.Main` |
| 10 | the real JVM boots | `head instances/smoke/logs/game-output.log` | log4j events incl. `226 Datafixer optimizations took 81 milliseconds`, then `[LWJGL] Platform/architecture mismatch … JVM platform: macOS aarch64 21.0.13.1 … Platforms available on classpath: windows/x64, windows/arm64` — **the exact stream-2 boundary**: java runs, natives rules are still Windows-shaped |
| 11 | epsilon (25) + compact-headers CDS | `create Modern --mc 26.4` + `launch modern --detach` | 152 runtime files, `launched`; `lib/server/classes_coh.jsa` 16 367 616 bytes; plan has `-XX:+UseCompactObjectHeaders`; `bin/java` is `Mach-O 64-bit executable arm64`; game output again reaches LWJGL |
| 12 | gamma (17) CDS | `…/gamma/bin/java -Xshare:dump` (ferro's exact invocation) | `classes.jsa` 13 516 800 bytes, exit 0, silent |
| 13 | missing-component error | `ferro --root $R java repair jre-legacy` | `Error: Mojang never published `jre-legacy` for Apple Silicon (Java 8 covers Minecraft 1.16.5 and older). Minecraft before 1.19 is not supported by this build; versions that old also lack arm64 game libraries, so a custom Java installation cannot rescue them.` — same shape for `java-runtime-alpha` (16, 1.17.x) and `java-runtime-beta` (transitional 17, 1.18.x) |
| 14 | custom-java validation accepts a real one | `ferro --root $R settings modern --java <gamma>/bin/java` | stored: `path = "…/java-runtime-gamma/jre.bundle/Contents/Home/bin/java"` |
| 15 | validation rejects broken picks | same command with variants | copy chmodded 644 → ``is not executable (missing the execute bit — `chmod +x` would fix it)``; `/usr/bin/javac` → `is not a java executable (java)`; `/nope/java` → `is not an existing java executable file` |
| 16 | repair re-applies exec bits | `chmod 644 bin/java lib/jspawnhelper` then `ferro java repair java-runtime-delta` | both files back to `-rwxr-xr-x` (the files were *not* re-downloaded — hash-skipped — proving the chmod pass runs on the repair path) |
| 17 | removal protection | `ferro --root $R java remove java-runtime-delta` | `Error: java-runtime-delta is used by Smoke; remove those instances or change their Java first` — `used_by` resolved through the macOS layout |
| 18 | demo root, platform layout | `ferro demo .verify/demo-root --force` + `java list` | 20 instances; runtimes list with correct components and `used_by`; five system installs with correct vendors/versions: Microsoft 25 (JAVA_HOME), Azul 21 (PATH), Eclipse Adoptium 17.0.13 (JavaVirtualMachines), Oracle 11.0.29 (java_home), BellSoft 1.8.0_482 (Program Files) |
| 19 | demo custom java probes end-to-end | `…/jvms/oracle/jdk-11/bin/java -version` → `openjdk version "11.0.29" ferro-demo`; `ferro --root $R settings survival-plus --java <it>` | accepted — the demo's POSIX fake java is a working shell script (Windows demo java stays inert bytes, validation there doesn't probe) |
| 20 | core tests | `cargo test -p ferro-core` | `test result: ok. 388 passed; 0 failed; 2 ignored` (52 s) — the 2 ignored are the pre-existing intentional ones from Wave 1 |
| 21 | clippy | `cargo clippy --workspace` | **0** warnings/errors |
| 22 | Windows parity, typecheck | `cargo check --workspace --target x86_64-pc-windows-gnu` | **0** warnings/errors |
| 23 | Windows parity, tests compile | `cargo check -p ferro-core --target x86_64-pc-windows-gnu --tests` | **0** warnings/errors |
| 24 | Windows parity, full build+link | `cargo build --workspace --target x86_64-pc-windows-gnu` | `Finished` — exit 0 |

## Live-verified Mojang facts (2026-12-16)

Index `https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json`:

- **`mac-os-arm64`**: `java-runtime-gamma`/`gamma-snapshot` 17.0.21.1-1, `java-runtime-delta` 21.0.13.1-1,
  `java-runtime-epsilon` 25.0.5.1-1. **No** `jre-legacy`, `java-runtime-alpha`, `java-runtime-beta`,
  `minecraft-java-exe` — matches the scan exactly.
- **`mac-os`** (x86_64): everything incl. `jre-legacy` 8u74-cacert462b08 — present and available for the
  Rosetta fast-follow (see below).
- Version → component (live version JSONs): 1.19.2/1.20.4 → gamma/17, 1.21.1 → delta/21, 26.4 → epsilon/25,
  1.18.2 → beta/17 (the one pre-1.19 component that is *also* Java 17 but was never published for arm64).
- Delta arm64 manifest (`piston-meta …/f5dc2b849c04…/manifest.json`): 84 directories, **142 files**,
  **205 links**; every file lives under `jre.bundle/Contents/Home/`; **every file entry carries an explicit
  `executable` boolean** — true for exactly the 30 `bin/*` tools plus `lib/jspawnhelper` (which the JVM's
  posix-spawn fallback needs). Every link entry is a `legal/<module>/*` license-dedup symlink into
  `legal/java.base/`; zero functional links, so skipping links loses only redundant license copies.
- **Correction to the scan**: it says "the runtime manifest carries no mode info" — wrong, the `executable`
  field is authoritative and present on every entry. ferro now honors it instead of blanketing `bin/`
  (same end result for the tools, plus correct treatment of `jspawnhelper` and no guessing).
- The manifest also offers an `lzma` download variant per file; ferro keeps using `raw` (unchanged
  behavior, and `raw` is what the sha1 in the index ecosystem consistently pins).
- Mojang's mac runtimes ship **no `Info.plist`** — `jre.bundle` is `Contents/Home` and nothing else, so no
  bundle semantics anywhere matter.
- The runtime `release` file contains only `JAVA_VERSION` and `MODULES` (no `IMPLEMENTOR`/`OS_ARCH`) — true
  on Windows too, so the empty vendor/arch fields for managed runtimes in `java list` are unchanged
  cross-platform behavior, not a regression.
- `bin/java` is a plain Mach-O arm64 executable (not a universal binary, not a shell wrapper).
- Java 17 arm64 `-Xshare:dump` works fine (Java 17 CDS on macOS arm64 is not the historically flaky
  combination it was on other platforms).

## What was built

### 1. `JavaLayout` platform helpers (`crates/core/src/java.rs`, top section)

The module docs carry the layout table. The helpers:

- `JAVA_EXE_NAMES` — `["javaw.exe", "java.exe"]` on Windows, `["java"]` elsewhere; `is_java_exe_name`
  (case-insensitive, both default filesystems are) replaces every hardcoded name comparison
  (`core::is_java_executable`, `settings`, `java_manage::inspect_java`).
- `home_exe(home)` / `runtime_home(dir)` / `runtime_exe(dir)` — macOS runtimes unpack to
  `<runtimes>/<component>/jre.bundle/Contents/Home`, Windows/Linux flat into the component dir.
- `runtime_root_of_exe(exe)` — the inverse, verified by **round-tripping** through `runtime_exe`, so a
  system `.jdk` bundle (same depth, wrong bundle name) is never mistaken for a runtime. Used by
  `core::runtime_component` (preflight) and `gc` — both previously counted two parents, which would have
  silently orphaned every runtime on macOS (gc) or mislabeled components (preflight).
- `cds_dir(home)` — `bin/server` Windows, `lib/server` POSIX.
- `console_exe(exe)` — the javaw→java.exe swap on Windows, identity elsewhere; used by the installer-processor
  path in `launch.rs` and `-Xshare:dump`.
- `runtime_platform()` — the index key, a *function* (`mac-os-arm64` on this host). Doc'd: the Rosetta
  fast-follow for pre-1.19 only needs a different key here (`mac-os`); layout, extraction, exec bits and CDS
  are identical because the layout is a property of the OS family, not the architecture.

### 2. Runtime download (deliverable 2)

- `RuntimeFile::File` now deserializes `executable` (default false). After `ensure_all` — on both the install
  and repair paths — `apply_executable_bits` chmods every marked file to 0755. Running it on repair matters:
  files whose hash matched are *not* re-downloaded, so the pass is the only thing that fixes a runtime whose
  bits were stripped (acceptance #16).
- Manifest relative paths are validated (`Normal` components only — no `..`, no roots, no empties). This is a
  small new hygiene check on Windows too; the manifest is sha1-pinned, but defense in depth is cheap here.
- Link entries remain deliberately skipped, now with the verified justification in the doc comment.
- Fast path of `ensure_runtime` keys off `runtime_exe(dir).is_file() && marker` — correct on both layouts.
- The error for a component missing from `mac-os-arm64` is specific about *why* (see acceptance #13) instead
  of the bare "Mojang has no X for Y". Windows keeps the original wording.

### 3. CDS (deliverable 2, ported not deferred)

`ensure_base_cds` unchanged in shape: runs the console java `-Xshare:dump` (plus `-XX:+UseCompactObjectHeaders`
for Java 25+), skips when the archive exists. Only the paths changed (`console_exe`, `cds_dir`). Both archive
flavors verified generated by ferro's own launch wiring: `classes.jsa` (delta/21) and `classes_coh.jsa`
(epsilon/25). The JVM writes the archive read-only (0444) — noted, harmless (ferro never modifies it; repair
doesn't touch it since it's not a manifest file — same as Windows).

### 4. System Java detection (deliverable 3)

`system_detection_input` is now per-platform. macOS collects, without ever executing java:

- `/Library/Java/JavaVirtualMachines` + `~/Library/Java/JavaVirtualMachines` entries (`.jdk` bundles resolve
  to `Contents/Home` — `java_home()` learned the bundle shapes),
- `/usr/libexec/java_home -V` parsed (`<version> (<arch>) "<implementor>" - "<title>" <path>` — path after
  the last quote; parser unit-tested against real output incl. a path with spaces),
- Homebrew `/opt/homebrew/opt/openjdk*` → `libexec/openjdk.jdk/Contents/Home`, plus `/usr/local/opt` (x86_64
  brew — exactly what a Rosetta fast-follow would want to find),
- `JAVA_HOME`/`PATH` as before, except `/usr/bin` PATH entries are skipped: Apple's `java` there is a
  trampoline that re-execs a registered JVM, and treating `/usr` as a Java home would be a false positive on
  every stock Mac.

`DetectionInput` gained `sourced_homes: Vec<(PathBuf, label)>` for the picker/JVMs-dir candidates; Windows
input construction is untouched (`registry_homes` still formats `Registry · <vendor>`). Detection dedup keys
on unix now **canonicalize** before folding (`sys::fold_key`), collapsing the Cellar/‌opt/‌JVMs-alias triple
into one install (unit-tested with a real symlink pair; acceptance #1 shows it live). `inside()` got the
unix variant (separator-aware, fold-keyed). Release-file parsing unchanged and portable.

Deliberately unchanged: detection still never executes java (fast, side-effect-free) and never checks the
execute bit — a broken-permission JDK is worth *reporting*; executability is enforced at the settings
boundary instead.

### 5. Custom-java validation (deliverable 4)

`java_manage::validate_custom_java` (used by `settings::apply_local`):

1. name must be a platform java executable name; 2. must be an existing file; 3. prefers the console-less
sibling where the platform has one (unchanged Windows behavior); 4. **POSIX only**: probes `<exe> -version` —
exec-bit precheck with a `chmod +x` hint in the error, spawn with piped output, 15 s timeout with kill,
non-zero exit rejected with an stderr tail. Windows validation stays file-only: the traps are POSIX-shaped,
and the Windows demo root ships inert fake exes that a probe would reject (the POSIX demo java is a working
script instead — acceptance #19).
5. The probe only runs when the path *changed* vs. the stored config, because the settings UI sends
`java_path` on every save and JVM startup latency per save would be a regression. Hand-edited dead paths are
still caught by preflight (`JavaMissing`), the existing net.

### 6. Demo fixtures (the java-layout slice of stream 5, pulled in as forced by this stream)

- Runtimes are generated in the real platform layout (`jre.bundle/Contents/Home` on macOS) — required
  because preflight/gc/plans resolve runtime java through the layout helpers; anything else would be demo
  data lying about the world. File count per runtime is 7 on both platforms (Windows: `java.exe`+`javaw.exe`;
  POSIX: `java`+`lib/jspawnhelper`), so the gc test arithmetic is unchanged.
- POSIX demo java executables are working `/bin/sh` scripts answering `-version` (needed so validation probes
  pass in demo mode — acceptance #19).
- `system_java_fixtures` is now the single table of truth; `java_detection_input` arranges the same homes per
  platform (`registry_homes` Windows, `sourced_homes` macOS). This fixed a real bug my first pass introduced:
  macOS fixture vendors were the detection *labels* and oracle's version was wrong.
- Still stream 5's, untouched here: crash-report text, fake update install layout, `OS_NAME="Windows"` in
  demo release files.

### 7. Smaller wiring changes

- `launch.rs`: processor java via `console_exe`; classpath separator was already correct from Wave 1.
- `gc.rs`: runtime-dir derivation via `runtime_root_of_exe` (correct depth per layout).
- `core.rs`: preflight managed-runtime exe path via `runtime_exe`; `runtime_component` inverse; test fixtures
  platform-shaped (`write_fake_java` writes `bin/java` on unix, no .exe anywhere).
- `java_manage::installed_runtimes` reads `release` from `runtime_home` (macOS: inside the bundle).
- `instance.rs`/`preflight.rs`/`settings.rs`/CLI help: javaw-specific wording neutralized.
- preflight detail string no longer hardcodes "java.exe or javaw.exe".

## Composition with stream 2's version gate (deliverable 6)

Two independent layers, ordered correctly:

1. **Stream 2's gate (version scope)**: Minecraft < 1.19 is refused at instance creation/launch with the
   product-level reason — no arm64 LWJGL natives exist before 3.3.1, so the game *cannot* run natively
   regardless of Java. This is the message users should normally see.
2. **This stream's backstop (runtime availability)**: if a pre-1.19 instance exists anyway (imports,
   hand-edited metadata, or the gate arriving later), resolving its managed runtime fails with the
   specific component-level truth: `jre-legacy`/`alpha`/`beta` were never published for Apple Silicon.

Neither layer duplicates the other: the gate talks about game support, the runtime layer about download
availability. Both deliberately avoid implying a custom Java helps — it doesn't, because natives are the
harder blocker. Documented in `java.rs`'s module docs.

**Rosetta fast-follow, designed-in not bolted-on**: adding it later means (a) downloading the x86_64
`mac-os` runtime — only `runtime_platform()` gains an arch dimension; layout/exec-bits/CDS code is untouched
because `jre.bundle` is the macOS layout for both arches; (b) stream-2-side selection of x64 natives
classifiers; (c) possibly preferring x86_64 system JDKs in detection (arch is already parsed from release
files — `/usr/local/opt` scanning is already in place). No rework of anything in this stream.

## Deliberate deviations & decisions

- **Probe is POSIX-only.** The spec asked for the probe under custom-java validation; Windows keeps its exact
  prior validation because (a) the exec-bit/wrong-arch traps are POSIX-shaped, (b) the Windows demo root
  cannot ship working fake executables, so probing there would break demo settings saves — a regression, not
  parity. Documented at `validate_custom_java`.
- **`executable` honored over blind `bin/` chmod** — the scan believed the manifest carries no mode info; it
  does. Net effect identical for `bin/*` plus correct `jspawnhelper` coverage and no over-chmodding.
- **Symlink links still skipped** — verified zero functional links; creating them would need traversal
  validation for no functional gain. License dedup copies are cosmetic.
- **`lzma` download variant unused** (smaller downloads possible later; behavior unchanged).
- **Canonicalizing dedup keys on unix only.** Windows keys unchanged verbatim. This also means two *genuinely
  distinct* installs hardlinked/symlinked into each other collapse — correct on macOS where that spelling
  duplication is exactly how JDKs are distributed.
- **Demo slice pulled into this stream** (runtimes layout + detection fixtures): unavoidable, since the demo
  root's java is exercised by this stream's own acceptance (preflight `used_by`, gc, validation). Everything
  non-java in demo.rs untouched.

## Notes for the milestone integration / other streams

- **Stream 2**: `-XstartOnFirstThread` arrives free once rules report osx — verified present in live 1.21.x/26.x
  JSONs per the scan. The launch evidence above shows *exactly* where the java stream ends: JVM boots,
  datafixer runs, LWJGL then complains only windows natives are on the classpath.
- **Stream 5**: demo java runtime fixtures now platform-shaped; remaining demo work is crash text, update
  fixture layout, `OS_NAME` strings in release files (deliberately left — they're cosmetic flavor).
- **UI spike**: `ui/java.odin` hardcodes javaw.exe/java.exe in the picker filter, labels
  (`"Use any javaw.exe or java.exe on this PC"`) and `other_java_executable` — needs macOS variants
  (filter `java`, no console-twin concept). The FFI/api surface itself is unchanged: `JavaInstall.path` is
  already the right executable per platform, so the UI mostly needs label/filter changes.
- **CLI hint text** now says "the java executable" instead of "javaw.exe".
- The `/usr/bin/java` trampoline *is* accepted as a custom java if explicitly picked (it genuinely works) —
  it is only excluded as a PATH-detection candidate, where it would be a false positive for a home.
- `gc` now protects runtime dirs through the layout-aware inverse; a stray `.jdk`-shaped directory inside
  `runtimes/` is correctly *not* protected (round-trip verification).
- `ferro java repair` on a component with no arm64 build (e.g. alpha) now errors *before* touching the
  network for files — cheap and clean.
- One transient regression found and fixed during this stream thanks to the parity gate: a pointer-mutability
  typo in the Windows registry scan (`null()` vs `null_mut()`), plus a dead-field warning on Windows — both
  fixed before commit; final parity state is warnings == 0 on `check`, `--tests` and full `build`.

## Test inventory additions (macOS target, all passing)

`java::tests`: layout shapes, `runtime_root_of_exe` round-trip incl. `.jdk` rejection, exe names per platform,
`cds_dir` location, manifest path validation, missing-component messages, `executable` flag parsing.
`java_manage::tests` (new): `.jdk`/`Contents` home resolution, `java_home -V` line parsing (real captured
output + spaces-in-path), symlink-alias dedup, unix `inside`, validation rejections, POSIX probe end-to-end
with shell-script java (exec bit + failure modes). `core::tests` preflight fixtures adapted platform-shaped.
Total core suite: **388 passed, 0 failed, 2 ignored** (the same two intentional ignores as Wave 1).
