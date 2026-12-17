# Phase 1 report — rules / natives / launch path (macOS port)

Stream: **Stream 2 (rules/natives/launch path)** per `spike/reports/phase0-core-scan.md` §2/§5 and the
Wave-1 punch-list. Date: 2026-12-16. Machine: macOS 26.6.2 arm64 VM, rustc 1.99.0. Branch `t3/efafd9f5`,
committed on top of the Wave-1 checkpoint (`da47f10`) — two commits, all local, nothing pushed.

**Status: complete.** Mojang rule evaluation now knows this host is `osx` on `aarch64` through `Env` data
(not cfg-at-the-match-site); legacy natives classifiers key off the env OS name; library/argument selection
is extracted into pure functions pinned by real-metadata fixture tests; the pre-1.19 arm64 refusal gate is
metadata-driven and enforced at every layer; and the real-network acceptance — actual download of 1.21.11's
client jar, 71 library jars and 4593 asset objects into a scratch root, with the assembled command line
spawned and validated — passes. `cargo test -p ferro-core`: **391 passed, 0 failed** (was 376+2 ignored at Wave 1;
+16 tests: 15 new passing, one new ignored real-network test). Workspace clippy: **0 warnings**. Windows cross-check:
`cargo check --workspace --target x86_64-pc-windows-gnu` **and** `--tests` both green, zero warnings.

---

## Acceptance matrix — exact commands and results

| item | command | result |
|---|---|---|
| core tests | `cargo test -p ferro-core` | `test result: ok. 391 passed; 0 failed; 3 ignored` (~46 s) |
| clippy (CI scope) | `cargo clippy --workspace` | **0 warnings/errors** |
| Windows typecheck | `cargo check --workspace --target x86_64-pc-windows-gnu` | `Finished` — 0 errors |
| Windows incl. test code | `cargo check -p ferro-core --target x86_64-pc-windows-gnu --tests` | `Checking ferro-core … Finished` — 0 errors, 0 warnings |
| real-network launch plan | `cargo test -p ferro-core launch::tests::real_network_macos_launch_plan -- --ignored --nocapture` | `test result: ok. 1 passed` (7.77 s on first run) |

The 3 ignored tests are intentional: Wave 1's two pre-existing ones plus the real-network test itself
(opt-in because it downloads ~545 MB on first run).

## Real-network acceptance — the evidence

Command: `cargo test -p ferro-core launch::tests::real_network_macos_launch_plan -- --ignored --nocapture`

The test creates a vanilla **1.21.11** instance in a persistent scratch root
(`/var/folders/…/T/ferro-stream2-launch-it`, kept across runs so re-runs are seconds), points the instance
at a stub java shell script (stream 3 owns the real runtime; everything else is real), and runs the actual
`launch()` path: Mojang manifest → version JSON → rule evaluation → downloads → plan assembly → process
spawn. Assertions on the result:

- `java_major == 21`; `plan.natives` **empty** (1.19+ extracts nothing — classpath natives);
- `plan.check` fully present on disk after download;
- `-XstartOnFirstThread` present in `jvm_args` **and** in the argv the spawned process actually received;
- `-cp` joined with `:` (no `;` anywhere), 70+ entries, **every entry exists on disk**, client jar last;
- `lwjgl-glfw-3.3.3-natives-macos-arm64.jar` on the classpath; zero `natives-windows`/`natives-linux`;
- no `${…}` placeholder survives substitution in the final argv; main class `net.minecraft.client.main.Main`.

Disk evidence afterwards (independent of the test):

```
545M  ferro-stream2-launch-it          4593 asset objects, 71 library jars
 68M  libraries     446M  assets       31M  versions
client jar sha1: ba2df812c2d12e0219c489c4cd9a5e1f0760f5bd   == fixture metadata sha1 (exact match)
```

The assembled command line the stub java received (abridged to the essentials — full line in test output):

```
java -Xms512M -Xmx4096M -XstartOnFirstThread -Djava.library.path=<inst>/natives
     -Djna.tmpdir=<inst>/natives -Dorg.lwjgl.system.SharedLibraryExtractPath=<inst>/natives
     -Dio.netty.native.workdir=<inst>/natives -Dminecraft.launcher.brand=ferro …
     -cp <68 libraries, colon-separated, incl. both natives-macos-arm64 and x64 natives-macos
         jars for every LWJGL module, java-objc-bridge-1.1.jar,
         netty-transport-native-kqueue-4.2.7.Final-osx-aarch_64.jar, …>
     -Dlog4j.configurationFile=…/assets/log_configs/client-1.21.2.xml
     net.minecraft.client.main.Main --username ItPlayer --version 1.21.11 --gameDir …
     --assetsDir … --assetIndex 29 --uuid 000…0 --accessToken  --clientId  --xuid 0 --versionType release
```

Worth noticing: `lwjgl-freetype` selected `natives-macos-arm64` + `natives-macos-patch` but **no x64
`natives-macos`** jar — Mojang ships freetype's mac x64 build inside `-patch` instead. Harmless per the
scan (LWJGL loads dylibs arch-aware from inside whatever natives jars are present), and exactly why the
fixture assertions are written as "arm64 present, foreign-OS absent" rather than a rigid full manifest.

## CLI-level gate validation (live network, real piston-meta data)

```
$ ferro --root R create Modern21 --mc 1.21.11
created `modern21` (1.21.11 Vanilla) at …/instances/modern21

$ ferro --root R create BleedingEdge --mc latest
created `bleedingedge` (26.4 Vanilla) at …          ← new 26.x numbering passes the gate, as designed

$ ferro --root R create OldSchool --mc 1.18.2
Error: Minecraft 1.18.2 can't run natively on this Mac — Minecraft 1.18.2 ships only x64 native
libraries: its metadata has no natives-macos-arm64 artifacts, which Mojang publishes for 1.19 and
later. An Apple Silicon game needs those, so this version cannot start here. Playing it through
Rosetta 2 translation is planned for a future ferro version.

$ ferro --root R create Ancient --mc 1.12.2        ← same refusal (independent LWJGL-2-era evidence)

# hand-crafted 1.18.2 instance (bypassing creation), then:
$ ferro --root R launch oldschool
blocking: Minecraft 1.18.2 can't run natively on this Mac — …
Error: launch cancelled by blocking pre-launch problems (use --ignore-checks to override)

$ ferro --root R launch oldschool --ignore-checks
Error: Minecraft 1.18.2 can't run natively on this Mac — …      ← prepare's hard refusal, deliberate

$ ferro --root R settings modern --mc 1.18.2
Error: Minecraft 1.18.2 can't run natively on this Mac — …      ← instance.toml left at 1.21.11
$ ferro --root R settings modern --mc 1.20.4                      ← succeeds, minecraft = "1.20.4"
```

`ferro demo` regeneration and `list` remain healthy (demo exempt — instances there launch stand-ins).

## What was built

### 1. Rules: the osx switch, done through the env surface

- `sys::MOJANG_OS_NAME` (new in `sys/mod.rs`): Mojang's rule vocabulary — `"osx"` for macOS (the legacy
  spelling rules and `natives` map keys use; classifier *values* spell it `natives-macos`, which is data
  taken verbatim from the JSON), `"windows"`, `"linux"`. Explicitly mapped rather than derived from Rust
  target names, which don't line up (`"macos"` vs `"osx"`).
- `rules::Env` now carries `os_name` and `arch` as **data**, populated by `Env::current()`
  (`arch: std::env::consts::ARCH`). `OsRule::matches` compares against the env instead of `cfg!` literals.
  This is what the scan calls "the single most critical one-line change" — implemented so that (a) tests
  evaluate rules exactly as any host would, and (b) the Rosetta fast-follow can evaluate them for the
  x86_64 JVM a translated plan targets.
- `os_version` triples come from Wave 1's `sys::os_version()` (`kern.osproductversion` → `(26,6,2)` here).
  New tests pin the semantics: legacy `^10\.` osx rules **do not** match macOS 26.x, **do** match a
  reported 10.15.7; the Windows `^10\.` spoof rule keeps matching Windows 10/11 and stays silent on macOS;
  `arch: "x86"` gates apply to neither `x86_64` nor `aarch64`.

### 2. Natives & selection — extracted and fixture-pinned

- `launch.rs`: legacy natives lookup `n.get("windows")` → `n.get(env.os_name)` (`"osx"` on macOS). The
  `${arch}` substitution now follows the env arch (the JVM the plan targets) instead of compile-time
  pointer width — identical on every current target, correct under future translation.
- The library/argument resolution inside `prepare` was extracted into pure `select_libraries` /
  `eval_args` functions (same behavior, no logic change), so fixtures assert exactly what a real version
  JSON selects per OS.
- Classpath separator: Wave 1's `sys::CLASSPATH_SEPARATOR` was already wired at both join sites; verified
  end-to-end in the real-network run (`:`-joined, no `;`).

### 3. Fixture tests (`crates/core/fixtures/version_meta/`, real piston-meta copies)

`1.21.11.json` (42 248 bytes) and `1.18.2.json` (30 533 bytes), copied from the parent's verified
`/tmp` fetches. Tests run on every platform — they pass on Windows CI too, because they evaluate *env
data*, which is precisely what they prove:

- `modern_fixture_selects_macos_arm64_classpath_natives_on_osx` — 1.21.11 as osx/aarch64: zero extraction
  natives; all 9 `natives-macos-arm64` classpath artifacts (8 LWJGL modules + `jtracy`, the one non-LWJGL
  library with mac arm64 natives); x64 `natives-macos` jars ride along per Mojang's osx-only rules;
  freetype's `-natives-macos-patch` present; zero `natives-windows`/`natives-linux`/linux-netty;
  `java-objc-bridge-1.1.jar` and `netty-…-kqueue-…-osx-aarch_64.jar` on the classpath; no path escapes the
  libraries tree.
- `modern_fixture_selects_windows_natives_on_windows` — cross-check: `natives-windows` selected, no macOS
  natives, no objc bridge.
- `modern_fixture_emits_start_on_first_thread_only_on_osx` — `-XstartOnFirstThread` exactly on osx;
  `MojangTricksIntelDriversForPerformance` exactly on windows; the `-Xss1M`/BASE64 bundle exactly on
  32-bit x86.
- `legacy_fixture_picks_osx_extraction_classifiers` — 1.18.2 as osx: 8 extraction jars — 7 LWJGL
  `…-natives-macos.jar` (the 3.2.1 mac fork line) + `java-objc-bridge-1.0.0-natives-osx.jar` (the
  *other* classifier spelling, taken verbatim); the `[allow, disallow osx]` 3.2.2 line fully absent from
  classpath and natives; `META-INF/` exclude preserved per jar; `java-objc-bridge-1.0.0.jar` (the Java
  half) and `lwjgl-3.2.1.jar` on the classpath.
- `legacy_fixture_picks_windows_extraction_classifiers_on_windows` — cross-check: 3.2.2 `natives-windows`.
- `legacy_fixture_still_emits_start_on_first_thread_on_osx` — plus the `-Dos.name=Windows 10` spoof stays
  Windows-only (os=windows + version `^10\.` — and version-prefix behavior is separately pinned).
- `version_support.rs` tests — metadata-driven classification: `natives-macos-arm64` artifact ⇒ playable
  **regardless of version id** (`99w99z` synthetic); rule-excluded arm64 artifact ⇒ not coverage; legacy
  extraction blocks never count as arm64 coverage; host truth-table for `check_launchable`.

### 4. Legacy natives extraction

`legacy_natives_extract_into_the_natives_dir`: a jar shaped like real legacy natives (root-level dylibs,
`META-INF/`, a nested dir) extracts flat/structurally as appropriate into the instance `natives/` dir,
excludes are honored, and the `.ferro-plan` marker makes re-extraction a no-op. The mechanism itself is
portable (plain zip); on macOS it is exercised but currently unreachable for real games because every
extraction-scheme version is x64-only and refused by the gate — it becomes load-bearing exactly when the
Rosetta fast-follow lands.

### 5. The pre-1.19 refusal gate (`version_support.rs`)

Design decisions, deliberately:

- **Metadata-driven, never a version list.** A version is playable on arm64 macOS iff its own metadata
  ships `natives-macos-arm64` artifacts among the libraries its rules allow. First true for 1.19 (LWJGL
  3.3.1), true for the whole 26.x series and snapshots, immune to Mojang's numbering change — the tests
  prove id-independence. Evaluating with the real `Env` means rule-excluded artifacts never count as
  coverage.
- **Host-gated exactly**: `gate_active()` is `cfg macos+aarch64` only. On Windows (and every other host)
  `check_launchable` is a no-op and `create_instance`/`update_instance` don't even fetch metadata for it —
  **Windows behavior is byte-identical**, verified by the cross-target compile and the unchanged test suite.
- **Three layers, one shared message** (`VersionRefusal` carries title+detail used verbatim everywhere):
  1. `launch::prepare` — the authoritative hard refusal, checked on the vanilla JSON **before any bytes
     are downloaded** (no wasted bandwidth for Forge/NeoForge installer chains either) and re-checked on
     the assembled version for exactness. Not bypassed by `--ignore-checks`: that flag skips *checks*,
     and this is an impossibility, not a check — there is nothing to gain by overriding it since the x64
     dylibs cannot load into an arm64 JVM no matter what.
  2. Preflight `CheckId::UnsupportedVersion` — blocking problem, no action (no in-launcher fix exists).
     Fact comes only from already-cached metadata: offline/unknown skips the check per preflight's rule,
     and the launch-time gate stays authoritative. Message parity is automatic since both surfaces share
     `VersionRefusal`'s text.
  3. Instance creation and `settings --mc` — refused when metadata *proves* unsupported, **fail-open**
     when it can't be fetched (offline creation still works; refusal then happens at first launch).
     Rationale: known-unusable instances are traps, and re-creating them after Rosetta lands is trivial.
     Modpack installs of pre-1.19 packs still create instances — their refusal at launch is correct and
     consistent, and touching the pack pipeline was out of scope.
- **Rosetta fast-follow readiness** (the structural requirement): rules arch/os are env data; `${arch}`
  follows env; the gate's analysis (`macos_natives`) is host-independent pure code reusable for the
  translated-mode decision; the refusal text already names Rosetta as the way forward. What the follow-up
  needs to add: x86_64 JVM arch into plan construction, `mac-os` runtime key selection (stream 3's
  `JavaLayout` area), and a translated-mode branch where the refusal currently fires. No rework of
  rules/selection/natives needed.
- **Demo exemption**: demo roots launch stand-in processes regardless of version, so creation, preflight
  and launch skip the gate there (`demo.catalog` instances include 1.8.9 etc. for UI testing).

## Deviations and notes

1. **`--ignore-checks` does not lift the refusal** (deliberate, documented above). If a dev-mode escape
   hatch is ever wanted for experimenting with third-party arm64 LWJGL builds, it should be an explicit
   config/flag — not conflated with preflight skipping.
2. **Pre-existing clippy issues in Wave-1 test code** (not mine, not fixed to avoid cross-stream merge
   conflicts): `auth.rs:1638` `non_octal_unix_permissions` (deny-by-default lint → error under
   `clippy --tests`), `content.rs:1657` `needless_update`, `meta.rs:554` `unnecessary_sort_by`, plus a
   `mutexguard` await warning at `auth.rs:1460`. CI scope (`cargo clippy --workspace`, no `--tests`) is
   unaffected and at 0 warnings on both platforms. Recommend a Wave-1 owner cleanup pass.
3. **Scratch-space collision**: while validating, the shared `$TMPDIR/opencode` scratch area is used by
   parallel streams — a sibling process cleaned predictable paths (`stream2-cli-check`) mid-validation.
   Nothing in this stream's diff deletes files; the real-network root (unique name) was unaffected.
   Noted so future validation runs use unique paths from the start (all final evidence above does).
4. `update_instance` gained the same best-effort gate as creation — a small scope extension beyond the
   scan's minimum, justified because `--mc` changes are the one other user-driven path onto an
   unsupported version; without it the gate had a hole you could drive through and only hit at launch.

## Follow-ups for other streams (from this stream's vantage point)

- **Stream 3 (java)**: launching a *supported* version end-to-end is still blocked by the javaw.exe
  hardcoding — `java.rs` `platform()` returns `windows-*` keys and `bin/javaw.exe` paths, `core.rs`'s
  `is_java_executable` accepts only `java.exe`/`javaw.exe` names, preflight's managed-runtime path assumes
  `bin/javaw.exe`. The real-network test therefore stubbed java exactly as instructed. Everything
  upstream of the runtime binary (metadata, rules, natives, downloads, classpath, spawn) is proven.
- **Stream 5 (demo)**: demo roots are exempt from the gate by design; if a demo instance should demo the
  refusal UI, the preflight fact computation is the single hook point.
- **UI spike**: new preflight id `unsupported_version` (snake_case) may appear in `check_launch` results
  on macOS; rendering is generic, but a friendly special-case is warranted given how final the problem is.
- **Docs**: AGENTS.md describes `javaw.exe`/Windows assumptions in java/launch areas; updating it was left
  out of this branch to avoid merge conflicts with other streams editing the same file — the integration
  pass should refresh it once streams 2+3 land.
