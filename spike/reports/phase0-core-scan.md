# Phase 0 scan — what the Rust core needs for the macOS port

Scope: `crates/core`, `crates/ffi`, `crates/cli`, `crates/sign` and the workspace `Cargo.toml`. The Odin UI and
`crates/installer` (Win32 installer) / `crates/shaderc` (D3DCompiler shim) are covered by the UI spike and are only
noted where the core's contract touches them. Decisions already made: **arm64 only, macOS 14+, unsigned/adhoc,
Metal UI, self-update deferred** — the self-update section is therefore an inventory, not a porting plan.

Verified facts beyond the repo are marked **[verified]** with their source. Everything else cites file:line in this
repo. Effort estimates: *trivial* (< 1 h), *small* (hours), *medium* (a day or two), *large* (multi-day).

---

## 1. Data root & filesystem paths

**Today (`crates/core/src/paths.rs`)**: `Paths::resolve` tries explicit `--root`, then `FERRO_HOME`, then portable
mode (`portable.txt` next to the exe → `<exe dir>/data`), then `%APPDATA%\ferro`
([paths.rs:17-27](../../crates/core/src/paths.rs)). The fallback errors with "APPDATA is not set" anywhere else.
The rest of the layout (`meta/`, `libraries/`, `assets/`, `versions/`, `runtimes/`, `instances/`, `accounts.dat`,
`config.toml`) is platform-neutral join logic ([paths.rs:28-52](../../crates/core/src/paths.rs)).

**macOS replacement**: `~/Library/Application Support/ferro`. macOS has no standard env var; hardcode
`NSHomeDirectory()` equivalent — in practice `$HOME` + `/Library/Application Support/ferro` (the `dirs` crate or 5
lines of std env are enough; no need for the `dirs` dependency for one path). Keep the override chain identical.
Portable mode works unchanged on macOS (decide whether the portable marker sits next to the binary inside
`ferro.app/Contents/MacOS/` or next to the `.app` bundle — recommend next to the `.app`, since writing inside a
bundle is fragile once bundles are ever signed/notarized). **Effort: trivial.**

**Filesystem semantics — the big hidden dependency.** The core assumes Windows filesystem behavior in several
places; macOS APFS is *close but not identical*:

- `crates/core/src/fs.rs` is entirely Win32: `extended_path` (`GetFullPathNameW` + `\\?\` verbatim prefixes,
  [fs.rs:50-76](../../crates/core/src/fs.rs)), `long_path_name` ([fs.rs:79-100](../../crates/core/src/fs.rs)),
  `write_atomic` + ACL copying (`GetSecurityInfo`/`SetSecurityInfo`, [fs.rs:1-33](../../crates/core/src/fs.rs)),
  and `rename_replace` → `MoveFileExW` with `MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH` plus a 200-attempt
  retry loop for `ERROR_ACCESS_DENIED/SHARING_VIOLATION/LOCK_VIOLATION`
  ([fs.rs:360-383](../../crates/core/src/fs.rs)).
  - **macOS**: plain `std::fs::rename` is atomic and replaces existing files on POSIX; there is no sharing
    violation, no locking of open files, no ACL inheritance problem, no MAX_PATH (1024-byte component / 1024ish
    path limits are never hit in practice). `write_atomic` becomes write-temp + `rename` + optionally `fsync`.
    The whole retry loop can disappear (keep it harmless or cfg it out). `extended_path`/`long_path_name` callers
    (download lock key at [download.rs:887-891](../../crates/core/src/download.rs), path comparisons in
    `launcher_import`) can fall back to `std::path::absolute`/lexically-normalized paths. **Effort: small** —
    but it is the module everything else funnels through, so it lands first.
- **Case sensitivity**: default APFS is case-insensitive but *case-preserving*, like NTFS — but the comparison is
  Unicode-normalization-aware, not Windows' simple UTF-16 uppercase folding. The core implements Windows folding
  itself: `windows_uppercase` via `RtlUpcaseUnicodeChar` ([fs.rs:36-48](../../crates/core/src/fs.rs)), used for
  content file keys ([content.rs:222-231](../../crates/core/src/content.rs)), download lock keys
  ([download.rs:887-891](../../crates/core/src/download.rs)), gc keys ([gc.rs:71-73](../../crates/core/src/gc.rs),
  though that one uses Unicode `to_lowercase` internally and is self-consistent), and path identity in
  `launcher_import` ([launcher_import.rs:520-529, 569](../../crates/core/src/launcher_import.rs)).
  - **macOS**: APFS normalization is Unicode-aware (NFD-ish), so a mod dropped as `ü.jar` and referenced as
    `ü.jar` in NFC vs NFD forms is the *same file* on macOS but *different* under Windows folding. Recommendation:
    keep a `fold_key` helper with platform-specific implementation (on macOS: lowercase + normalize, or simply
    reuse the simple-uppercase table ported to pure Rust — the table is deterministic and self-consistent, and all
    comparisons are internal to ferro, so exact NTFS fidelity doesn't matter; what matters is matching what the
    *filesystem* does). For phase 1, simplest correct choice: implement `windows_uppercase` semantics in pure Rust
    (a small Unicode simple-uppercase table or `char::to_uppercase` per UTF-16 unit — close enough for ASCII-heavy
    mod file names, with a documented caveat for edge cases like `ß`/`ẞ`) and keep one comparison function used
    everywhere. `RtlUpcaseUnicodeChar` has no crate replacement; `CompareStringOrdinal` appears **only in tests**
    ([content.rs:1442](../../crates/core/src/content.rs)) so production never calls it. **Effort: small.**
- **Hard links**: store dedup uses `std::fs::hard_link` ([content.rs:192](../../crates/core/src/content.rs)) —
    portable as-is. GC reclaims store files whose link count is 1 via `win::link_count` →
    `GetFileInformationByHandle.nNumberOfLinks` ([win.rs:119-129](../../crates/core/src/win.rs),
    [gc.rs:62](../../crates/core/src/gc.rs)). **macOS**: `std::os::unix::fs::MetadataExt::nlink()` — one line.
    **Effort: trivial.** Note the AGENTS.md constraint: store files must remain hard links, not symlinks; APFS
    supports hard links to files fine (not directories — not needed).
- **Reparse points/junctions/symlinks**: `fs.rs` opens files with `FILE_FLAG_OPEN_REPARSE_POINT` variants and
  `launcher_import` detects junctions to avoid traversal; `launcher_import.rs:13` imports `FILE_ATTRIBUTE_*` for
  its link detection ([launcher_import.rs:13](../../crates/core/src/launcher_import.rs)). **macOS**: symlinks only
  (`std::fs::symlink_metadata` + `file_type().is_symlink()`); no junctions, no 8.3 aliases, no verbatim paths.
  The import logic gets *simpler*: `is_symlink` replaces reparse-point checks, canonicalize replaces the
  UNC/verbatim key normalization. **Effort: medium** (spread across `launcher_import`, see §12).
- **Trailing dots/spaces and DOS device names**: `instance::version_component` and zip/zip-entry validation reject
  `CON`, `nul.txt`, `COM1`, trailing dots ([instance.rs:113](../../crates/core/src/instance.rs),
  [launcher_import.rs:337-382](../../crates/core/src/launcher_import.rs),
  [self_update.rs:644-664](../../crates/core/src/self_update.rs) area). These are Windows-only invalid names —
  on macOS `CON.txt` is a perfectly legal file a modpack zip may genuinely contain. **Keep the validation
  everywhere data may be re-imported on Windows later** (a modpack exported on macOS could be imported on Windows),
  but treat it as *cross-platform data hygiene*, not filesystem enforcement: the checks can stay exactly as they
  are, they're pure string logic. No porting cost, but don't delete them. **Effort: trivial (keep as-is).**

## 2. Process spawning & lifecycle

**Today**:

- Game spawn: `Command::new(&plan.java)` with `creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)`,
  stdio redirected to the instance log file, preceded by `win::stop_inheriting_std_handles()`
  ([launch.rs:121-130](../../crates/core/src/launch.rs)). The flags mean: no console window, independent process
  group so Ctrl+C in the launcher's terminal never reaches the game.
- `stop_inheriting_std_handles` clears `HANDLE_FLAG_INHERIT` on stdin/stdout/stderr so a detached game doesn't
  hold the caller's pipe open ([win.rs:12-21](../../crates/core/src/win.rs)).
- Demo fake game: `cmd /d /c "ping -n 46 127.0.0.1 >nul"` with `CREATE_NO_WINDOW`
  ([demo.rs:908-913](../../crates/core/src/demo.rs)).
- Loader installer processors and `-Xshare:dump` run java with `CREATE_NO_WINDOW`
  ([installer.rs:644-651](../../crates/core/src/installer.rs), [java.rs:16,123](../../crates/core/src/java.rs)).
- Kill/wait: the game-exit watcher is portable (`spawn_blocking` + `child.wait()`,
  [api.rs:899-910](../../crates/core/src/api.rs)); `child.kill()` is portable. `taskkill /PID /T /F` appears only
  in **test code** ([api.rs:1362](../../crates/core/src/api.rs), [core.rs:1539,1903](../../crates/core/src/core.rs)).
- Process identity for `game_is_running` / the update owner: `win::process_creation_time` /
  `win::process_running` via `OpenProcess`+`GetProcessTimes`+`WaitForSingleObject`
  ([win.rs:25-58](../../crates/core/src/win.rs)), consumed by `instance::note_launch`/`game_is_running`
  ([instance.rs:172-191](../../crates/core/src/instance.rs)) and the update journal `Owner`
  ([self_update.rs:772-788](../../crates/core/src/self_update.rs)).
- Self-update handshake: `WaitForMultipleObjects` on a named event + the child process handle
  ([self_update.rs:1138-1153](../../crates/core/src/self_update.rs)) — deferred, see §11.

**macOS replacement**:

- No console concept: `DETACHED_PROCESS`/`CREATE_NO_WINDOW`/`CREATE_NEW_PROCESS_GROUP` all dissolve. For detaching
  use `setsid` — Rust exposes this as `std::os::unix::process::CommandExt::process_group(0)` (stable since 1.64)
  or plain pre-exec. In practice: the game writing to a file means terminal signals mostly don't apply anyway;
  `.process_group(0)` is the direct equivalent of `CREATE_NEW_PROCESS_GROUP` and worth doing so a CLI Ctrl+C
  doesn't SIGINT the game.
- Handle inheritance: on Unix all fds are `CLOEXEC` by default in Rust except explicitly duplicated stdio; the
  entire `stop_inheriting_std_handles` concern doesn't exist. Keep a no-op or cfg'd-out shim.
- Process identity: `proc_pidinfo(pid, PROC_PIDTBSDINFO)` via the `libproc` FFI (or `sysctl(KERN_PROC_PID)`)
  gives `pbsd.pbi_start_tvsec/usec` — the exact macOS equivalent of creation time, needed so a reused pid is never
  mistaken for a running game/update owner. Alternatively `kill(pid, 0)` + start-time compare; no crate needed,
  ~40 lines of FFI against `libproc` (system library, no dependency). `process_running`: `kill(pid, 0)` succeeds +
  start time matches. Zombie caveat: a dead child not yet reaped still "exists" — same as Windows'
  handle-held-open caveat, so mirror the `WaitForSingleObject` logic with a `waitpid` non-blocking probe where the
  child is ours. **Effort: small.**
- Demo fake game: `cmd ping` needs a Unix replacement — `sh -c "sleep 45"` / exit 1 for crash. **Trivial**, but
  see §13: demo generation has many small Windows-isms.
- Tests using `taskkill` need `kill` or `child.kill()` reworks — they're test-only. **Trivial.**

## 3. File locks & cross-process coordination

**Today — three distinct mechanisms**:

1. **Open-without-sharing**: `share_mode(0)` exclusive opens, retried against `ERROR 32/33` (sharing/lock
   violation) — used for the per-instance operation lock ([mrpack.rs:426-435](../../crates/core/src/mrpack.rs)),
   the account store lock ([auth.rs:181-199](../../crates/core/src/auth.rs)), and the update lock
   ([self_update.rs:750-769](../../crates/core/src/self_update.rs)). On Windows the *open itself fails* while
   another process holds it; no explicit lock API is used. `share_mode(1)` (FILE_SHARE_READ only) in tests
   simulates a locked file ([mrpack.rs:1327](../../crates/core/src/mrpack.rs),
   [self_update.rs:1699-1702](../../crates/core/src/self_update.rs)).
2. **`std::fs::File` locking**: `lock_shared()` / `try_lock()` for the blocked-files staging coordination
   ([blocked.rs:362-384](../../crates/core/src/blocked.rs)) — already cross-platform std API (Windows:
   `LockFileEx`; Unix: `flock`).
3. **In-process registries**: the download lock registry is process-local `Mutex<HashMap>` + `.part` file opened
   without delete sharing ([download.rs:876-1006](../../crates/core/src/download.rs)) — cross-process exclusion
   there relies on `share_mode(FILE_SHARE_DELETE)` so a second ferro process can't open the same `.part` for
   writing.

**macOS replacement** — the semantics differ in ways that matter:

- Unix has no share modes; opening a file never fails because someone else has it open. The replacement for
  mechanism (1) is **advisory locking on the lock file**: `File::try_lock()`/`lock()` (std, uses `flock` on
  macOS). Two subtleties:
  - `flock` locks are per open-file-description: two `File::open` of the same path *in the same process* can both
    lock. The Windows tests assert exclusion across handles in the same process
    ([mrpack.rs:1434-1435](../../crates/core/src/mrpack.rs), [self_update.rs:1642-1655](../../crates/core/src/self_update.rs)).
    In practice ferro's locks are always cross-process in intent, but the tests as written would behave
    differently — they need `flock`-aware rewrites (or in-process mutexes layered under the file lock).
  - `flock` is advisory: nothing stops a *non-cooperating* process from writing `accounts.dat`. Acceptable —
    Windows share modes only ever blocked cooperating processes in practice too, because the locker is ferro
    itself. Document it.
  - **Effort: small** — the shape of the code (retry loop, deadline) survives; only the acquire primitive changes
    and the error matching (`ERROR 32/33` → `try_lock` returning `Err`/`WouldBlock`) moves.
- Mechanism (2) is already correct on macOS: `flock` shared/exclusive on the staging lock. Nothing to do.
- Mechanism (3): without share modes, two ferro processes *can* both open the same `.part`. The in-process
  registry does nothing cross-process today either — actually on Windows the exclusion *is* the share mode.
  Port note: switch the `.part` open to also take `try_lock()` on it (flock) so cross-process exclusion is
  preserved; cost is a few lines in `open_part_exclusive_sync`
  ([download.rs:988-998](../../crates/core/src/download.rs)). **Effort: small.**
- `staging/blocked/.lock` shared/exclusive probing ([blocked.rs:362-390](../../crates/core/src/blocked.rs)) —
  already `std` locking, portable.

## 4. Java: runtimes, detection, launch

**Mojang runtime download (`crates/core/src/java.rs`)**:

- `platform()` is hardcoded `windows-arm64`/`windows-x64` ([java.rs:54-56](../../crates/core/src/java.rs)).
  The key becomes `mac-os-arm64` (arm64-only decision simplifies this to a constant).
- **[verified]** the runtime index — fetched live from
  `https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json`:
  - `mac-os-arm64` HAS `java-runtime-delta` 21.0.13.1-1, `java-runtime-epsilon` 25.0.5.1-1,
    `java-runtime-gamma`/`-snapshot` 17.0.21.1-1 — i.e. Java 17/21/25, covering Minecraft 1.18+.
  - `mac-os-arm64` has **NO `jre-legacy` (Java 8)**, no `java-runtime-alpha`/`beta` (Java 16/17 transitional),
    no `minecraft-java-exe`. The x86_64 `mac-os` key has everything incl. `jre-legacy` 8u74.
  - Consequence 1: **Minecraft ≤ 1.16.5 (Java 8) and 1.17.x (Java 16/alpha) have no official arm64 runtime.**
    Options to document/decide: (a) run the x86_64 (`mac-os`) runtime under Rosetta 2 — x86_64 Java 8 + x86_64
    LWJGL natives actually work translated; (b) detect/offer third-party JDKs (Azul/Temurin arm64) via the
    existing custom-java path; (c) declare < 1.18 unsupported in v1 of the port. This is the single biggest
    *scope* question the scan surfaces for game-version coverage.
  - Consequence 2: the exact missing-component behavior already exists as an error path ("Mojang has no
    `{component}` runtime for {}", [java.rs:63-68](../../crates/core/src/java.rs)) — it will just trigger more
    often.
- **Runtime layout differs**: on macOS the manifest unpacks to `jre.bundle/Contents/Home/...` — the java binary
  is `jre.bundle/Contents/Home/bin/java` (there is no `javaw` anywhere; that's a Windows console-suppression
  artifact). **[verified]** against the live `mac-os-arm64` delta manifest: 142 files incl.
  `jre.bundle/Contents/Home/bin/java` as a plain `file` entry, 205 `link` entries — but *every* link is a
  `legal/` license dedup symlink; zero functional links. Ferro currently **skips `Link` entries entirely**
  ([java.rs:82-84](../../crates/core/src/java.rs)) — fine even on macOS (only license text files go missing);
  optionally implement symlinks later. `javaw.exe` hardcoding: `ensure_runtime` returns
  `dir.join("bin").join("javaw.exe")` ([java.rs:91](../../crates/core/src/java.rs)) and checks
  `bin/server/classes.jsa` + `bin/java.exe` for CDS ([java.rs:118-123](../../crates/core/src/java.rs)); the
  demo mirrors this ([demo.rs:982-983, 1055](../../crates/core/src/demo.rs)). All of these become
  `jre.bundle/Contents/Home/bin/java`, `lib/server/classes.jsa` — note **lib not bin** for the server dir on
  macOS/Linux JDK layout. **Effort: medium** — a `JavaLayout` per-platform helper (exe path, home path, CDS
  dir, no-window flag) threaded through java.rs/java_manage.rs/launch.rs/installer.rs/demo.rs.
- **Execute bits**: Mojang runtime files download as plain bytes; on Windows nothing needs `+x`. On macOS
  `bin/java` (and `bin/javac` etc.) must be `chmod +x`'d after download — otherwise spawn fails with permission
  denied. The download pipeline has no permission step today; add a post-download pass over `bin/*` (or use zip
  metadata — the runtime manifest carries no mode info, so unconditional chmod of `bin/` files is the pragmatic
  move). **Effort: small** — but a classic "everything looks right yet spawn fails" trap; belongs in the Java
  workstream's acceptance test.
- `-Xshare:dump` CDS generation is portable once the java path is right; drop `CREATE_NO_WINDOW` behind the
  platform abstraction.
- **System Java detection (`java_manage.rs`)**: Windows sources are `JAVA_HOME`/`PATH` (portable logic,
  [java_manage.rs:214-216](../../crates/core/src/java_manage.rs)), registry scan — already `#[cfg(windows)]` with
  a `#[cfg(not(windows))]` empty fallback in place ([java_manage.rs:323-445](../../crates/core/src/java_manage.rs)),
  and `ProgramFiles` vendor folders ([java_manage.rs:219-229](../../crates/core/src/java_manage.rs)).
  Executable validation requires `bin\java.exe`/`bin\javaw.exe` ([java_manage.rs:111-130](../../crates/core/src/java_manage.rs)).
  **macOS**: candidates are `/Library/Java/JavaVirtualMachines/*/Contents/Home`,
  `~/Library/Java/JavaVirtualMachines/*/Contents/Home`, `/usr/libexec/java_home` (Apple's picker — can be run
  or its listing parsed), Homebrew (`/opt/homebrew/opt/openjdk*`), plus `JAVA_HOME`/`PATH` as-is. The `release`
  file parsing is fully portable. Detection never executes java, so it's cheap. `inside()` path containment uses
  `\` separators + case folding ([java_manage.rs:554](../../crates/core/src/java_manage.rs)) — route through the
  shared path-fold helper. **Effort: medium.**
- **Launch-time java selection** (`launch.rs`): picks `java.exe` over `javaw.exe` for installer processors so
  console output works ([launch.rs:191-197](../../crates/core/src/launch.rs)) — the javaw/java distinction is
  Windows-only; on macOS there is just `java` and processors already inherit captured stdout. Simplifies.
- `-XstartOnFirstThread`: **[verified]** in 1.21.11's version JSON the osx-only JVM arg rule
  `{"action":"allow","os":{"name":"osx"},"value":["-XstartOnFirstThread"]}` exists (GLFW requirement). ferro
  evaluates argument rules generically ([launch.rs eval](../../crates/core/src/launch.rs)), so this arrives for
  free **once rules know the OS is osx** — see §5. The macOS UI spike should still note the consequence: the
  game's main thread requirement is real and unrelated to ferro's own UI.

## 5. Natives & rules evaluation

**Today**: `rules.rs` hardcodes the OS name — `n == "windows"` matches everything
([rules.rs:71](../../crates/core/src/rules.rs)); `Env::current()` only carries `os_version` from
`win::os_version()` ([rules.rs:46-50](../../crates/core/src/rules.rs)). Arch matching already handles
`arm64|aarch64` ([rules.rs:72-77](../../crates/core/src/rules.rs)).

**macOS replacement**: the os-name check must become a `cfg!(target_os)` switch: `"windows"`, `"osx"` (Mojang's
legacy spelling for macOS), `"linux"`. This is **the single most critical one-line change in the port**: every
library and argument rule keys off it. `os_version` for macOS: `sysctl kern.osproductversion` or the
`NSProcessInfo` version — needed only because legacy rules like `{"name":"osx","version":"^10\\."}` exist in old
version JSONs; the tuple compare logic is already generic. **Effort: trivial for the switch, small for
os_version.**

**Natives — the good news, verified against live metadata**:

- **[verified]** Modern Minecraft (1.19+, verified with 1.19/1.19.2/1.20.1/1.21.11): no `natives`/`classifiers`
  blocks at all. Natives are plain artifact library entries whose Maven coordinate carries the classifier
  (`org.lwjgl:lwjgl-glfw:3.3.3:natives-macos-arm64`), gated only by `os.name` rules — both `natives-macos` (x64)
  and `natives-macos-arm64` ship in the same JSON, x64 first. **[verified]** the jars themselves lay natives out
  arch-aware (`macos/arm64/org/lwjgl/liblwjgl.dylib` resp. `macos/x64/...` inside the jar), so LWJGL 3.3.x loads
  the right dylib from the classpath and a wrong-arch jar alongside it is harmless. Since they stay on the
  classpath (not extracted — extraction only happens for legacy `natives` blocks,
  [launch.rs:230-246 vs 440-470](../../crates/core/src/launch.rs)), **the modern path needs no arch filtering at
  all**; the osx rule change alone makes 1.19+ work. Also `[verified]` `io.netty:netty-transport-native-kqueue`
  ships as `osx-aarch_64` artifact entries the same way.
- **[verified]** 1.13–1.18.x (checked 1.16.5/1.17.1/1.18.2): legacy `natives`+`classifiers` scheme with osx keys
  `natives-macos` **and** `natives-osx` (both appear across libs — LWJGL3 uses `natives-macos`, older/other libs
  use `natives-osx`; ferro's lookup `n.get("windows")` at [launch.rs:230](../../crates/core/src/launch.rs) must
  become "osx key → either classifier value", which is trivial since the JSON gives the exact string). These are
  x86_64-only dylibs (no arm64 LWJGL 3.2.x exists). Extraction into `natives/` is portable already
  ([launch.rs:454-470](../../crates/core/src/launch.rs)) — the only platform part is which classifier is chosen
  and the `${arch}` substitution (macOS legacy keys don't use `${arch}`, but keep the substitution generic).
- **[verified]** ≤ 1.12.2 (checked 1.8.9/1.12.2): LWJGL **2**.x (`org.lwjgl.lwjgl:lwjgl:2.9.4-nightly-20150209`),
  osx key `natives-osx`, x86_64-only, plus the `ca.weblite:java-objc-bridge` osx-only library exists even there
  (checked 1.18.2: present; it's in 1.21.11 as 1.1). Same Rosetta story.
- **Scoping note for the port**: arm64-native play is only possible for **1.19+** (first LWJGL with official
  macOS arm64 natives is 3.3.1, first used in 1.19). Everything older either runs under Rosetta 2 as a full
  x86_64 stack (x64 Java + x64 natives — the internally consistent option, since mixing arm64 Java with x64
  natives cannot work) or is unsupported. Combined with §4's missing `jre-legacy` for arm64, the clean v1 scope
  is: **1.19+ native; older versions explicitly deferred**. Worth a product decision note in phase 1.
- `rules` arch values: `{"os":{"arch":"x86"}}` gates `-XX:HeapDumpPath` style args in old JSONs; the existing
  match logic ([rules.rs:72-77](../../crates/core/src/rules.rs)) is already correct for aarch64.
- Classpath separator: hardcoded `;` in the classpath join and `classpath_separator` var
  ([launch.rs:331,345](../../crates/core/src/launch.rs)) and in the Forge/NeoForge installer processor invocation
  ([installer.rs:643](../../crates/core/src/installer.rs)) — must be `:` on macOS. Two-line change, but
  catastrophic if missed: `-cp` silently becomes one bogus path and the game fails with
  ClassNotFound. **Effort: trivial** (use `std::path::PATH_SEPARATOR`-style constant… note Rust doesn't expose
  the *classpath* separator directly — it's `:` on unix/`;` on windows, one `cfg` const).

## 6. Trash / recycle bin

**Today**: `win::recycle` uses `SHFileOperationW` with `FOF_ALLOWUNDO|FOF_NOCONFIRMATION|FOF_NOERRORUI|FOF_SILENT`
([win.rs:60-76](../../crates/core/src/win.rs)), called for world/screenshot/backup deletes
([saves.rs:323,336,351](../../crates/core/src/saves.rs)).

**macOS**: `NSFileManager trashItemAtURL` — the direct equivalent (undoable, ends in `~/.Trash`). Options:
`trash` crate (does exactly this on macOS, also covers Linux if ever needed — recommended, one dependency,
battle-tested) or ~30 lines of `objc2`/`core-foundation` FFI. Note behavior difference: trashing files on the
*same volume* is instant; `trashItemAtURL` can fail for items already in Trash or on some volumes — the error
message should stay user-facing as today. **Effort: trivial (with crate) / small (raw FFI).**

## 7. Networking & TLS

**Mostly portable already.** `reqwest` with `native-tls` ([workspace Cargo.toml:19](../../Cargo.toml)) — on macOS
`native-tls` uses Security.framework; no schannel-specific code exists anywhere in the repo. `system-proxy`
feature reads system proxy settings cross-platform. `getrandom`, `sha1/sha2/md-5`, `httpdate` are portable.
The single Windows networking dependency is the offline hint: `GetNetworkConnectivityHint` behind
`#[cfg(windows)]` **with an existing `#[cfg(not(windows))]` fallback returning false**
([download.rs:100-121](../../crates/core/src/download.rs)) — compiles as-is; optionally implement via
SystemConfiguration reachability later (it's advisory-only even on Windows, tested as such at
[download.rs:2104+](../../crates/core/src/download.rs)). **Effort: trivial** (nothing needed for v1).

## 8. Microsoft auth & credential storage

**Flow itself is platform-neutral**: browser auth-code + PKCE on a loopback `tokio` TcpListener
([auth.rs:879-885](../../crates/core/src/auth.rs)) racing device code; Xbox Live → XSTS → Minecraft chain all
plain HTTPS+JSON. `open_url` (`ShellExecuteW`, [win.rs:78-88](../../crates/core/src/win.rs)) is used to open the
browser — macOS replacement: spawn `/usr/bin/open <url>` (no dependency, always present) or `NSWorkspace`.
**Effort: trivial.**

**Credential storage is the real item**: `accounts.dat` is DPAPI-encrypted (`CryptProtectData`/`CryptUnprotectData`,
[win.rs:131-167](../../crates/core/src/win.rs); used at [auth.rs:209,215](../../crates/core/src/auth.rs)).
macOS replacement options:
1. **Keychain** (`security-framework` crate — maintained, thin over Security.framework): store the tokens as a
   generic password item, keep `accounts.dat` for everything else. Correct macOS-native answer; the file format
   changes shape (per-account keychain items vs one encrypted blob).
2. **Keychain-encrypted blob**: keep the exact file format, encrypt with a random key stored in Keychain —
   minimal logic change, one migration step.
3. Plain file with `0600` permissions — what most third-party launchers do; weaker but zero deps.
Recommend (2) as best effort/quality fit; either way the DPAPI blob format means **Windows roots are not
cross-portable** — no migration concern since a macOS port starts with fresh roots, but a user copying a Windows
root will hit a decrypt failure: make the error for that case explicit rather than generic. **Effort: medium.**
Note: on unsigned/adhoc builds, Keychain access works fine unsigned (no entitlements needed for generic-password
items in the login keychain), though macOS may prompt on first access — acceptable.

The account-store lock ([auth.rs:181-199](../../crates/core/src/auth.rs)) is covered in §3.

## 9. FFI layer (`crates/ffi`)

**Contract today** ([ffi/lib.rs](../../crates/ffi/src/lib.rs), 102 lines total — small and clean):

- cdylib `ferro.dll`; on macOS same crate-type produces `libferro.dylib` — zero build-system change needed in
  Rust (the Odin side's `core:dynlib` loading is the UI spike's problem).
- `ferro_create` returns an object plus `ferro_wait_handle`: a Win32 auto-reset event created with `CreateEventW`,
  `SetEvent` called from the `notify` closure whenever events are queued ([ffi/lib.rs:12-18, 56-57](../../crates/ffi/src/lib.rs)).
  The UI `MsgWaitForMultipleObjects`s on it. The handle is deliberately leaked (documented in the comment).

**macOS replacement**: no direct equivalent of a waitable event handle the UI's main loop can multiplex. Options:
1. **Self-pipe / fd**: `ferro_wait_handle` returns a pipe read-end fd; the UI's event loop (whatever the Metal
   UI spike chooses — if it uses `CFRunLoop`/`dispatch`, a `dispatch_source` or `CFSocket` wrapping the fd is
   idiomatic) wakes when a byte appears; draining resets. This is the standard Unix pattern and preserves the
   exact contract shape ("a waitable thing you own, we signal").
2. **Callback-only**: expose a registration for a plain C function pointer invoked on event arrival and let the
   UI marshal onto its main thread itself. Simplest in Rust, pushes threading care onto the UI.
Recommendation: (1) — it keeps ferro-ffi's contract nearly identical across platforms (one `wait_handle` concept)
and the Odin/Metal UI can integrate a fd with whatever runloop it ends up having. The notify closure runs on a
tokio worker thread, so the pipe write must be non-blocking-tolerant (write of one byte, ignore EAGAIN if full —
the waiter drains and re-reads the queue anyway). **Effort: small.** Everything else in the FFI (JSON in/out,
`catch_unwind`, string ownership) is portable verbatim.

## 10. CLI (`crates/cli`)

- The CLI body is portable Rust/clap throughout ([cli/main.rs](../../crates/cli/src/main.rs)): ctrl_c handling
  uses `tokio::signal` (portable, [cli/main.rs:476-484, 707-716](../../crates/cli/src/main.rs)); progress bars,
  human-size formatting etc. trivially portable.
- **`ferro ui` control client is Windows-only**: connects to `\\.\pipe\ferro-ui-<pid>` and even *enumerates* pipes
  by reading `\\.\pipe\` as a directory ([cli/ui_control.rs:55-74](../../crates/cli/src/ui_control.rs)).
  **macOS replacement**: Unix domain socket at `$XDG_RUNTIME_DIR`-ish location — on macOS conventionally
  `$TMPDIR/ferro-ui-<pid>.sock` or inside the data root (`<root>/cache/ui-<pid>.sock` — recommended: discoverable,
  no tmpdir-per-boot randomness, matches how ferro already thinks about paths). Enumerating = reading that
  directory. The protocol (one JSON line per request/reply) is unchanged. This is a joint core/UI item — flag it
  to the UI spike since `ui/control.odin` implements the server side. **Effort: small.**
- `build.rs` (icon + version resources) already early-returns when `CARGO_CFG_TARGET_OS != "windows"`
  ([cli/build.rs](../../crates/cli/build.rs)) — the CLI should cross-compile today once its ferro-core dependency
  does. macOS binaries don't use embedded icons (that's the bundle's job). **Effort: trivial/none.**
- `ferro update` subcommands: deferred with self-update (§11) but note `apply` shells nothing platform-specific
  beyond what §11 covers.
- Exit-code/Ctrl+C semantics: `std::process::exit(130)` for Ctrl+C is already the Unix convention — free.

## 11. Self-update (inventory only — deferred by decision)

Not a porting plan; this is what exists so the deferral is informed. `self_update.rs` (1778 lines) is the most
Windows-coupled file in the core:

- **Install detection**: `REQUIRED_FILES = ferro-ui.exe/ferro.dll/ferro.exe` ([self_update.rs:33](../../crates/core/src/self_update.rs));
  `FERRO_RELEASE_BUILD` compile-time gate; installer vs portable detection via `.ferro-install.json`/`README.txt`.
- **Zip staging validation**: traversal/DOS-device/case-collision checks ([self_update.rs:644-664](../../crates/core/src/self_update.rs))
  — mostly pure logic, portable.
- **Swap mechanism relies on a Windows filesystem feature**: renaming a *running exe / loaded DLL* works on
  Windows. **On macOS this is also fine** — POSIX allows renaming/replacing running executables and loaded
  dylibs (unlike Windows it's actually unlink-safe too). So the swap design ports conceptually.
- Windows-only pieces: HKCU `DisplayVersion` registry writes ([self_update.rs:1081-1112](../../crates/core/src/self_update.rs)),
  named-event handshake `Local\ferro-update-<token>` + `WaitForMultipleObjects` + `OpenProcess`/`WaitForSingleObject`
  ([self_update.rs:1117-1203](../../crates/core/src/self_update.rs)), `staged ferro.exe --version` /
  `ferro-ui.exe --update-probe` health checks, the update lock (§3), owner pid+creation-time (§2).
- Demo-mode update simulation ([updater.rs:19-26](../../crates/core/src/updater.rs)) is portable-shaped and
  valuable for bring-up regardless of platform.
- macOS-specific future problems to record now (for when the deferral ends): `.app` bundle vs loose-binary
  distribution (the swapper expects a folder of loose files — a zip of loose binaries actually maps fine to a
  macOS portable layout; an `.app` bundle adds nesting but is still just a directory rename), Gatekeeper
  quarantine attribute propagation (files written by ferro itself don't get quarantined — quarantine is added by
  browsers/FlashLayer; self-extracted updates are clean), unsigned/adhoc means no notarization-check surprises,
  arm64-only means no universal2 asset questions. GitHub/GitCafe release asset naming would gain
  `ferro-<v>-macos-arm64.zip` alongside the Windows zip — the `installable()` asset matching is name-driven
  ([self_update.rs tests 1297-1299](../../crates/core/src/self_update.rs)).
- **Phase-1-relevant subset**: the update check itself (release list parsing, channel logic, `update.json`
  backoff) is portable pure logic and can compile on macOS with only the install-detection reporting
  "unsupported" — recommended so the port doesn't silently drop the feature surface; the UI can show
  "updates unavailable in this build" exactly like dev builds do today.

## 12. File associations, launcher import & misc

- **Launcher import** (`launcher_import.rs`, 5304 lines): the Windows-specific parts are (a) well-known root
  discovery — `%APPDATA%\PrismLauncher/instances`, `MultiMC`, `CurseForge/minecraft/Instances`, `.minecraft`,
  `ModrinthApp/profiles` ([launcher_import.rs:1871-1883](../../crates/core/src/launcher_import.rs)); macOS
  replacements: `~/Library/Application Support/PrismLauncher/instances`, `MultiMC.app` data / MultiMC is portable,
  CurseForge `~/Library/Application Support/CurseForge/minecraft/Instances` (if the CF mac app even persists —
  low priority), official launcher `~/Library/Application Support/minecraft`, Modrinth App
  `~/Library/Application Support/com.modrinth.theseus/profiles`; (b) Windows system-root refusal (`C:\Users`,
  `C:\Windows` external-link protections, [launcher_import.rs:627-678](../../crates/core/src/launcher_import.rs))
  — macOS equivalents (`/System`, `/`, `~` root itself) are trivial additions to a table; (c) reparse-point /
  junction handling (§1); (d) path identity keys (§1). The import *formats* (`mmc-pack.json`,
  `minecraftinstance.json`, Prism zips) are platform-neutral — most of the file is format logic that compiles
  as-is once the path helpers exist. **Effort: medium.**
- **File associations/misc Windows integration**: `.mrpack` association and uninstall entries live in the Win32
  installer (`crates/installer`, UI spike territory). Core-adjacent misc: none found — no shell extension, no
  protocol registration in core.
- **`demo.rs` — the test harness is Windows-shaped and must be ported deliberately** (UI testing depends on it):
  fake game is `cmd /c ping` ([demo.rs:908-913](../../crates/core/src/demo.rs)), fake runtimes write
  `bin/java.exe`+`bin/javaw.exe`+`server/jvm.dll` with `OS_NAME="Windows"` release files
  ([demo.rs:972-997](../../crates/core/src/demo.rs)), fake Java detection input mirrors registry/ProgramFiles
  ([demo.rs:1041-1055](../../crates/core/src/demo.rs)), junction fixtures use `cmd /C mklink /J`
  ([demo.rs:1207](../../crates/core/src/demo.rs)), crash-report fixture text says "Windows 11 (amd64)"
  ([demo.rs:2301](../../crates/core/src/demo.rs)), fake update install writes `ferro-ui.exe`-named files
  ([demo.rs:2506-2561](../../crates/core/src/demo.rs)). **Effort: medium** — mechanical but pervasive; the demo
  root's value is highest exactly during a port, so budget for it rather than skipping.
- **`diagnostics.rs`**: OS string from `win::os_version` ([diagnostics.rs:5938](../../crates/core/src/diagnostics.rs)),
  cpu/gpu/memory from `win::` ([diagnostics.rs:6174-6185](../../crates/core/src/diagnostics.rs)); also
  Windows-user redaction of 8.3 short-name stems ([diagnostics.rs:625,744,905,1770-1816](../../crates/core/src/diagnostics.rs))
  — the redaction logic ports trivially (8.3 aliases don't exist on macOS, so the short-name pass becomes a
  no-op; the username redaction still matters). macOS hardware strings: `sysctlbyname("machdep.cpu.brand_string")`
  **does not exist on Apple Silicon** — use `hw.model` (e.g. "Mac14,2") or IORegistry `IOPlatformDevice`/`product-name`;
  simplest respectable v1: `sysctl hw.model` + `sysctl machdep.cpu.brand_string` fallback. GPU on Apple Silicon:
  the SoC name suffices for diagnostics ("Apple M2" via `IORegistry` or just report the model). **Effort: small.**
- **`saves.rs` timestamp**: backup names use Win32 `GetLocalTime` ([saves.rs:341](../../crates/core/src/saves.rs)) —
  replace with `time`/`chrono` crate or 20 lines of `libc::localtime_r` FFI; no existing chrono dependency
  (workspace Cargo.toml has none). **Effort: trivial.**
- **`win::` leaf utilities**: `physical_memory_mb` (→ `sysctl hw.memsize`), `free_disk_bytes` (→ `statvfs`
  `f_bavail*f_frsize` — same "available to user" semantics as `GetDiskFreeSpaceExW`), `current_username`
  (→ `getpwuid`/`whoami`/`std::env::var("USER")`), `os_version` (→ `sysctl kern.osproductversion`), each a few
  lines. **Effort: trivial-to-small each; collectively small.** Recommend a `sys` module mirroring `win.rs`'s
  shape one-for-one so call sites barely change.

## 13. Workspace & crates (`Cargo.toml`)

- `windows-sys` is a **workspace-level unconditional dependency** of `ferro-core`, `ferro-ffi`, `ferro-installer`
  ([Cargo.toml:30](../../Cargo.toml), [crates/core/Cargo.toml](../../crates/core/Cargo.toml),
  [crates/ffi/Cargo.toml](../../crates/ffi/Cargo.toml), [crates/installer/Cargo.toml](../../crates/installer/Cargo.toml)).
  `windows-sys` *compiles* on macOS (it's all extern decls) but is dead weight and the imports fail at use sites
  anyway since the code paths aren't cfg'd. Port move: make it `target.'cfg(windows)'.dependencies` and add
  whatever macOS deps are chosen (`security-framework` and/or `trash` and/or `libc` — recommend `libc` for
  sysctl/statvfs/libproc, it's already in the transitive tree). **Effort: trivial.**
- `crates/shaderc` (D3DCompiler loader, [shaderc/main.rs](../../crates/shaderc/src/main.rs)) and
  `crates/installer` (Win32 installer) are Windows-only members: they won't build meaningfully on macOS — keep
  them in the workspace but either cfg their interesting internals or accept that `cargo test --workspace` on
  macOS must exclude them (decide: workspace `default-members` per-platform isn't a cargo feature, so CI on macOS
  would use `-p ferro-core -p ferro-cli -p ferro-ffi -p ferro-sign`). `crates/sign` is pure Rust+ed25519 — portable.
- `zip 9.8`, `image`, `walkdir`, `toml`, `base64`, `uuid`, `ed25519-dalek` — all portable, nothing to do.
- Rust toolchain note: the Windows toolchain is `x86_64-pc-windows-gnu`; macOS target is `aarch64-apple-darwin`,
  edition 2024 / `unsafe(no_mangle)` syntax in the FFI is already fine. The `#[link(name="ntdll")]`/
  `advapi32` extern blocks in `win.rs` ([win.rs:169,252](../../crates/core/src/win.rs)) are inside the
  Windows-only module, so they vanish with the cfg.

---

## Phase 1 work-breakdown

Ordered for parallelizability: stream 1 is on the critical path for everything; streams 2–5 can run in parallel
once it lands; 6–7 tail.

### Stream 0 — build skeleton (trivial, first)
- cfg-gate `windows-sys` as target-specific; make `ferro-core` compile for `aarch64-apple-darwin` with `win.rs`
  replaced by a `sys` facade + `sys/macos.rs` skeleton that `todo!()`s or no-ops everything not yet ported;
  cfg-out `crates/installer`/`crates/shaderc` from macOS builds; verify `cargo check -p ferro-core` green on
  macOS. Nothing behavioral. *Everything else branches from this.*

### Stream 1 — platform abstraction + filesystem core (small-medium, critical path)
- `sys` module (rename of `win.rs` shape): process creation-time/running (libproc), memory, disk free, username,
  os_version, link_count (st_nlink), cpu/gpu strings, open_url (`/usr/bin/open`), recycle (trash crate or FFI).
- `fs.rs` POSIX rewrite: write_atomic/rename, delete ACL/extended-path logic, unify the case-fold key helper.
- File locking: flock-based operation/account/update locks incl. `.part` exclusion; adapt the in-process
  exclusion tests.
- Classpath separator + PATH_SEPARATOR constants.
- Acceptance: `cargo test -p ferro-core` passes for fs/download/gc/content modules on macOS.

### Stream 2 — rules/natives/launch path (small, depends on 1)
- os-name `"osx"` switch + macOS os_version; natives classifier selection for legacy versions; `-XstartOnFirstThread`
  verification end-to-end against real metadata; extract path unchanged.
- Acceptance: unit tests replicating 1.21.11 and 1.18.2 JSON fixtures (already fetched: `/tmp/1.21.11.json`,
  `/tmp/1.18.2.json` — copy into test fixtures) selecting exactly the osx libraries and args.

### Stream 3 — Java (medium, depends on 1)
- `JavaLayout` platform helper; `mac-os-arm64` runtime download incl. `chmod +x` pass; CDS in `lib/server`;
  system-Java detection (JVMs dirs, java_home, Homebrew); custom-java validation for `bin/java`.
- Decide + implement the ≤1.18 story (recommendation: v1 refuses with a clear message; Rosetta x64 stack as a
  documented stretch — it is a *separate* runtime download key `mac-os` plus x64 natives selection, so it's
  additive later, not throwaway work).
- Acceptance: download delta runtime, spawn `java -version`, launch plan for 1.21.x produces a runnable command.

### Stream 4 — auth & secrets (medium, parallel to 3)
- Keychain-backed secret storage (blob-key variant) + migration-free fresh format; `open` browser integration;
  loopback flow unchanged. Lock from stream 1.
- Acceptance: sign-in round trip against the existing loopback test server; DPAPI-foreign file errors clearly.

### Stream 5 — demo root port (medium, parallel)
- sh-based fake game, `bin/java` layout fixtures, macOS-ish crash text, symlink fixtures instead of junctions,
  fake update install renamed per macOS layout decision.
- Acceptance: `ferro demo` root drives the ported CLI end-to-end offline (this is the bring-up harness for
  streams 2–4 too, so it can start early in parallel and iterate).

### Stream 6 — FFI + CLI integration (small, depends on 1)
- pipe-fd wait handle in `ferro-ffi`; Unix-socket ui_control client + coordinated server-side decision with the
  UI spike; CLI smoke.
- Acceptance: `ferro ui state/click` round trip against a test harness server.

### Stream 7 — tail: launcher import paths, diagnostics strings, saves timestamp, preflight wiring (small-medium)
- macOS well-known roots, system-root refusals, symlink-only link detection; `sysctl` hardware strings; localtime;
  preflight facts plumbed from the new sys module.
- Acceptance: import detection test on fixture trees; diagnostics bundle builds redacted on macOS.

### Explicitly deferred (already decided)
- Self-update beyond "compiles and reports unsupported": swap/rollback/handshake/registry pieces stay Windows
  until the macOS distribution format is decided (loose zip vs `.app`).
- x86_64 macOS support, universal binaries.
- ≤1.18 native gameplay (Rosetta or third-party LWJGL) unless re-scoped.

### Highest-risk items (order of attack within streams)
1. **Java runtime layout + exec bit** (stream 3): the only place where a silent assumption (javaw.exe exists)
   meets a hard failure at spawn time; mitigate first with a real-download smoke test.
2. **flock vs share-mode semantics** (stream 1): tests written against Windows open-failure semantics will pass
   or fail misleadingly; decide the locking test matrix explicitly.
3. **Case-folding key semantics** (stream 1): APFS normalization-vs-uppercase mismatch is subtle and only bites
   with non-ASCII mod file names; document the chosen rule in one place (`sys::fold_key`) and route every
   comparison through it.
4. **Legacy natives for 1.13–1.18** (stream 2): correct classifier selection is easy; the *runability* question
   is entirely the Rosetta/scope decision, not engineering.
