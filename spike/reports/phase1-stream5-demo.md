# Phase 1, stream 5: demo root on macOS

The demo data root (`ferro demo`) is the UI team's test harness, so it was ported deliberately rather than
left Windows-shaped. As of this stream the generator produces a fully working offline demo root on macOS:
every CLI acceptance flow passes end-to-end, `cargo test -p ferro-core` is green (372 passed), clippy is
clean, and `cargo check --workspace --target x86_64-pc-windows-gnu --tests` stays green (Windows parity —
the Windows demo is byte/behavior-identical to before this stream).

## What the demo exercises on macOS now

Verified end-to-end on a fresh generated root (offline, nothing touches the network):

- `ferro demo <dir> --force` generates 20 instances, 258 catalog projects, 4 accounts.
- `list`, `account list`, `account offline Dev`, `create Test --loader fabric` all work.
- `launch test --detach` runs the full progress pipeline and spawns the fake game (`sh -c "sleep 45"`,
  process-group-detached — Wave 1 already split the spawn; the game log is written before spawn):
  `game-output.log` contains `Loading Minecraft 26.3 with Fabric Loader` and the process is inspectable
  via `ps` while it lives.
- `launch crash-test` is correctly **blocked by preflight** (missing Loom API dependency); with
  `--ignore-checks` it launches, writes the crash-flavored log, and the game process exits 1
  (`game exited: exit status: 1`).
- `launch old-school` (1.8.9) fails fast with the new pre-1.19 refusal (see below).
- `java list` shows the three Mojang runtimes with versions parsed from their bundle `release` files,
  correct used-by attribution, and all six system-style JDKs with correct per-source labels.
- `java repair java-runtime-delta` rewrites the runtime in the macOS bundle layout.
- `clean` frees exactly the 4 debris files and nothing else.
- `updates survival-plus`, modpack install/update/import, blocked-file (Hand Delivered) flows: unchanged
  logic, already platform-neutral, covered by the demo unit tests.
- `update status` / `update check` report the deferral message (below) and quiet "up to date" instead of
  erroring every interval.

## Java fixtures (scan §4 layout)

This is the part that had to be right, because Settings → Java and the Java picker read exactly this shape:

- **Mojang runtimes** generate as `<runtimes>/<component>/jre.bundle/Contents/Home/` with `bin/java`
  (chmod 0755 — real downloaded runtimes must be chmod+x'd, so fixtures match the end state), `release`
  (with `OS_ARCH="aarch64"`, `OS_NAME="Darwin"`), `lib/modules`, `lib/server/libjvm.dylib`, `lib/jvm.cfg`.
  On Windows nothing changed: flat `bin/java.exe`+`bin/javaw.exe`+`server/jvm.dll`.
- Only **`java-runtime-epsilon`/`delta`/`gamma`** are generated on macOS. Mojang publishes no arm64
  `jre-legacy`, `alpha` or `beta` (no Java 8/16 for macOS arm64 — scan §4), so the demo must not fake them;
  their absence is precisely what the pre-1.19 refusal reflects. Note the UX consequence: "Old School"
  (1.8.9) passes `ferro check` clean on macOS, because preflight treats a missing managed runtime as
  downloadable-at-launch — correct on Windows, impossible on macOS, where no arm64 `jre-legacy` exists to
  download. The `demo::launch` refusal is therefore the *only* user-facing guard today, and stream 3 must
  close the same hole in the real launch path (either a blocking preflight check for versions with no
  arm64 runtime story, or a refusal when resolving the runtime download — the demo models launch-time
  refusal).
- **System JDKs** mirror real macOS detection locations, never the host machine:
  `demo/system-java/library-jvms/*.jdk/Contents/Home` (temurin-17, zulu-8), `user-jvms/amazon-corretto-11.jdk`,
  `homebrew/libexec/openjdk.jdk/Contents/Home` (Homebrew cellar `libexec` shape), plus flat-home JAVA_HOME
  (microsoft-jdk-25) and PATH (azul-zulu-21) entries. Detection input passes these as `jvm_roots` — a new
  `DetectionInput` field — with the same source labels the real scan uses. Oracle ships no arm64 macOS JDK 11,
  so Corretto 11 plays the Java-11 role and Zulu 8 the realistic arm64 Java 8.
- The "Custom Java" instance points at the `temurin-17.jdk` bundle executable on macOS (vs the registry
  tree path on Windows) and `write_launch_plan` resolves runtime java through the layout helper, so every
  plan on disk references `<component>/jre.bundle/Contents/Home/bin/java`.

**Core changes that fell out of this** (real bugs, not demo-only):

- `java_manage::installed_runtimes` read `release` at the component root; on macOS it lives inside the
  bundle, so runtimes listed as "unknown version". Now reads through `runtime_java_home`.
- `core.rs::runtime_component` and `gc.rs` runtime retention assumed `<runtimes>/<component>/bin/javaw.exe`
  depth (`parent().parent()`); both now walk ancestors to the `<runtimes>` parent — correct at both the
  Windows depth (2) and the macOS depth (5).
- New provisional helpers in `java_manage.rs`: `java_exe_name()`, `is_java_executable()`,
  `runtime_java_home()`, `runtime_java_exe()`, `java_exe_description()`. **These are marked provisional:
  stream 3 owns the final `JavaLayout` design — fold these into it when merging.** Same for the minimal
  macOS `system_detection_input` (`/Library/Java/JavaVirtualMachines`, `~/Library/...`, Homebrew cellar
  `/opt/homebrew/Cellar/openjdk*/<ver>/libexec`); `/usr/libexec/java_home` is deliberately not executed.
- `settings.rs` validation, `core.rs` `is_java_executable` and `preflight.rs` message text are now
  platform-aware (a unix JDK has no `javaw.exe`; the javaw-console preference is Windows-only in effect).

## Pre-1.19 refusal on macOS

`demo::launch` refuses Minecraft < 1.19 (and the beta/alpha/april-fools naming schemes) on macOS with:

> Minecraft 1.8.9 needs x86 Java and natives; the macOS arm64 port runs Minecraft 1.19 and newer
> (Rosetta support for older versions is planned). Windows runs this instance unchanged.

Rationale (scan §4/§5): LWJGL gained official macOS arm64 natives in 3.3.1 (first used in 1.19), Mojang
ships no arm64 `jre-legacy`/`alpha`/`beta`, and mixing arm64 Java with x64 natives cannot work — the only
path for old versions is a full Rosetta x64 stack, which is the documented additive fast-follow, not v1.
The refusal lives in `demo::launch` because demo mode bypasses real plan building; it carries a
`TODO(port stream 3)` marker to keep it in sync with the real launch path when streams 2/3 land it
(the real launcher must refuse the same versions through `launch`/`launch_check`).

**For UI workers**: "Old School" (1.8.9) is the fixture for this story — clicking Launch on it must
surface the refusal message. Its pre-launch check dialog shows *no problems* today (see the UX consequence
note above), so the refusal arrives as a launch error, not a blocking preflight row — match whatever the
real launch path ends up doing when stream 3 lands. On Windows the same instance launches the fake game
as before. Instances on 1.19+ (Forge Classics 1.20.1, NeoForge Adventures 1.21.1, Speedrun Practice
1.21.11, everything 26.x) launch normally on both platforms.

## What stays Windows-flavored deliberately

- **Launcher self-update fixtures are Windows-only** (`demo/fake-install`, `demo/releases.json`,
  `demo/releases/`, `update-fails`). The fixtures model the Windows distribution (loose exes,
  `uninstall.exe`, `*-windows-x64.zip`), and per `phase1-build-macos.md` macOS distribution is a `.app` zip
  with self-update deferred — its fixture shape doesn't exist anywhere yet, so generating Windows-shaped
  ones on macOS would make the demo lie. `generate_launcher_update` is `#[cfg(windows)]` with a comment
  pointing back here; when macOS self-update lands, generate macOS-shaped fixtures there instead of
  dropping the gate. On macOS demo roots `update_install` errors with a deferral explanation, automatic
  checks read the missing release list as "nothing to offer" (UpToDate — quiet, not error spam), and the
  six fixture-dependent updater tests are `#[cfg(windows)]`-gated with one negative macOS test
  (`non_windows_demo_roots_have_no_update_fixtures`) pinning the behavior.
- **Text flavor**: crash report System Details says "Mac OS X (aarch64) version 26.1" on macOS (vs
  Windows 11), game-log GL lines say Apple/Apple M4 (vs NVIDIA). Everything else in logs/crash reports is
  loader-shaped and identical on both platforms — deliberately, since the log analyzer and UI must handle
  the same content.
- **Junction fixtures**: POSIX has no junctions; symlinks exercise the same reparse-point scan paths in
  the import machinery (already split in Wave 1).
- The `updates`/`modpack`/CurseForge/servers/skins/themes fixtures are platform-neutral by construction
  and identical on both.

## Exec-bit note for stream 3

Demo java binaries are written `chmod 0755` on unix (`make_executable` in demo.rs). Real runtime downloads
on macOS must do the same — Mojang runtime manifests don't carry unix permissions, so the downloader
(stream 2/3) must chmod `bin/*` (at minimum `bin/java`) after extraction. The demo fixtures deliberately
model the *post-chmod* end state.

## Known pre-existing quirks (not this stream, both platforms)

- `ferro settings custom-java` (and memory-hog) error with the memory-ceiling message even when just
  *displaying* settings, because CLI `settings` always round-trips through `update_instance` validation
  and these fixtures are intentionally over the fake machine's 8 GB ceiling. Same on Windows.
- `ferro search sodium` / `install test iris` find nothing in demo mode — the catalog is procedurally
  generated fake projects, not real Modrinth names. Same on Windows.
- Three pre-existing clippy *warnings* in test-only code (`auth.rs` mutex-across-await,
  `content.rs`/`meta.rs` style) are visible with `--tests` on macOS; CI doesn't use `--tests`. Fixed one
  hard error on the way: `auth.rs` unix-only test used `from_mode(0)` (clippy `non_octal_unix_permissions`,
  deny-by-default) — now `0o000`. Without that, clippy could not pass on macOS at all.

## How UI workers should use the demo root

```
ferro demo .dev-data/demo --force
FERRO_HOME=.dev-data/demo <the UI binary>
```

On macOS the root is platform-flavored, so anything the UI renders about Java, runtimes, versions and
launch behavior is what a real macOS user would see — including the exec-bit, bundle paths in pickers,
the pre-1.19 refusal, and the absence of update UI fixtures (update settings rows will show the deferral
message; don't treat that as a bug). The demo-instance list is identical on both platforms, so
cross-platform screenshot comparison stays meaningful for everything except the deliberately-flavored
surfaces listed above.

## State

Branch `t3/255972d9`, all work committed locally (no push). `cargo test -p ferro-core`: 372 passed,
0 failed on macOS. `cargo clippy -p ferro-core` clean. `cargo check --workspace --target
x86_64-pc-windows-gnu --tests` green (Windows parity, verified with a forced recompile after the last edit).
