# Phase 1 report — platform abstraction + filesystem core (macOS port)

Streams: **Stream 0 (build skeleton) + Stream 1 (platform abstraction + filesystem core)**, per
`spike/reports/phase0-core-scan.md` §1–3 and the stream breakdown. Date: 2026-12-16.
Machine: macOS 26.6.2 arm64 VM, rustc 1.99.0 (`aarch64-apple-darwin` + cross-checked `x86_64-pc-windows-gnu`).
Owned fileset: `crates/**` + workspace `Cargo.toml`/`Cargo.lock`. Branch `macos-port`, uncommitted
working-tree state (shared tree, integration happens outside this stream).

**Status: complete.** ferro-core, ferro-ffi, ferro-cli, ferro-installer, ferro-shaderc and ferro-sign all
compile and link for `aarch64-apple-darwin` with zero warnings; the full ferro-core test suite passes
(376/376 run, 2 ignored — both intentional); clippy is clean; the CLI drives a scratch data root end-to-end;
and the **Windows target still builds warning-free** (full `cargo build`, not just check).

---

## Acceptance matrix — exact commands and results

All run from the workspace root. `$TMP` below is
`/private/var/folders/jj/fwmm45ns4dz80954vdr61l2w0000gn/T/opencode`.

| acceptance item | command | result |
|---|---|---|
| workspace compiles for macOS | `cargo check --workspace --target aarch64-apple-darwin` | `Finished` — **0 errors, 0 warnings** |
| workspace *builds* (incl. linking) | `cargo build --workspace --target aarch64-apple-darwin` | `Finished` — **0 errors** |
| core tests pass | `cargo test -p ferro-core --target aarch64-apple-darwin` | `test result: ok. 376 passed; 0 failed; 2 ignored` (40.6 s) |
| clippy clean | `cargo clippy -p ferro-core --target aarch64-apple-darwin` | **0 warnings** (workspace-wide clippy also 0) |
| CLI smoke, scratch root | `ferro --root $TMP/smoke-root-final create Test --loader fabric` | `created `test` (26.4 Fabric { version: "0.20.1" }) at …/instances/test` |
| | `ferro --root … account offline Dev` | `added offline account Dev (65058bfd…)` |
| | `ferro --root … list` / `account list` | correct rows; `* Dev … offline` |
| | `ferro --root … versions` | live metadata list (`26.4 release`, `26.3 release`, …) — real network round trip works |
| **Windows parity, typecheck** | `cargo check --workspace --target x86_64-pc-windows-gnu` | `Finished` — **0 errors, 0 warnings** |
| Windows parity, test code | `cargo check -p ferro-core --target x86_64-pc-windows-gnu --tests` | **0 errors, 0 warnings** |
| Windows parity, full build | `cargo build --workspace --target x86_64-pc-windows-gnu` | exit 0 — **0 errors** (cross-links with brew `mingw-w64` 14.0.0, windres 2.47) |

Baseline for the Windows side: the tree was warning-free before this stream, and Windows CI runs clippy with
`-D warnings` — so "zero warnings" (not merely zero errors) was the parity bar, and it is met. During the work
three dead-code regressions appeared transiently (a leftover duplicate `fn main` in the installer split, and
fold-helper visibility); all were found by this cross-check and fixed before this report.

Note on counting: `grep -c "^warning"` style counts in the transcript sometimes report exit 1 — that is grep
reporting *no matches*, i.e. zero warnings, not a failure.

## Test inventory (macOS target)

```
running 378 tests → test result: ok. 376 passed; 0 failed; 2 ignored
```

Per acceptance-relevant modules (counts of `ok` tests in the macOS run): fs 10, download 32, gc 2,
content 12, mrpack 14, filelock 3, launcher_import 70. No test was deleted anywhere; the two `ignored` are
pre-existing/intentional:

- `filelock::tests::cross_process_lock_probe` — ignored by design: it is the *child half* of the
  cross-process locking test and only runs as a spawned subprocess.
- `diagnostics::tests::perf_round6_linear_time_on_4mib_single_lines_of_keys` — pre-existing ignore
  ("release-mode perf test"), untouched.

### cfg-gated tests (compiled out per-platform, with the reason at each site)

Windows-domain tests — they encode NTFS/Win32 semantics that have no macOS meaning. Each is `#[cfg(windows)]`
with a comment, and the launcher-import ones carry `TODO(port stream 7)` notes where a unix variant should
exist later:

| test | why Windows-only |
|---|---|
| `launcher_import: import_accepts_a_source_root_in_short_path_form` | short (`8.3`) path names don't exist on APFS |
| `launcher_import: drive_root_links_are_refused_even_with_opt_in` | drive roots don't exist; the `/` refusal policy is stream 7 design work |
| `launcher_import: path_keys_use_windows_simple_case_folding` / `path_keys_keep_unpaired_surrogates_distinct` | Windows path-key identity, incl. unpaired surrogates that unix file names can't represent in UTF-16 form |
| `launcher_import: volume_guid_paths_keep_their_volume_prefix` | `\\?\Volume{GUID}\` verbatim prefixes |
| `launcher_import: windows_system_roots_are_refused_external_targets` | `C:\Windows`-style system roots |
| `launcher_import: game_root_junction_to_a_drive_root_is_refused` | drive-root refusal, as above |
| `launcher_import: importing_a_running_instance_says_to_close_it` | the detection watches Windows-launcher lock files (session.lock) — stream 7 |
| `launcher_import: user_facing_paths_hide_the_verbatim_prefix` | verbatim-prefix display rules |
| `java_manage: expands_registry_environment_references` | registry reading |
| `fs: write_atomic_normalizes_a_trailing_dot_component_like_std` / `write_atomic_supports_paths_longer_than_max_path` | Win32 path normalization / `\\?\` long-path behavior (unix counterparts `write_atomic_treats_a_trailing_dot_as_a_distinct_component` / `write_atomic_supports_deep_paths` exist and run) |

macOS-gated:

- `content: non_unicode_file_names_are_skipped_by_reconciliation` is `#[cfg(not(target_os = "macos"))]`:
  the test needs a file whose name is invalid UTF-8, and **APFS refuses to create such names at the VFS layer
  (`EILSEQ`)** — the scenario is unrepresentable on macOS. Runs everywhere else, including Windows.
- `sys::imp::tests::fold_units_leave_surrogates_and_expansions_alone` is `#[cfg(not(windows))]`: it tests
  `fold_unit`, the pure-Rust fallback table, which on Windows is replaced by the authoritative
  `RtlUpcaseUnicodeChar` path (covered end-to-end there by the neighboring test).

## What was built

### 1. `sys` platform facade (stream 1 core)

`crates/core/src/win.rs` → `crates/core/src/sys/` with `mod.rs` as the facade (explicit re-exports, no globs),
`sys/windows.rs` the original Win32 implementation **unchanged in behavior**, and `sys/macos.rs` the real
macOS implementation — not stubs:

- `process_creation_time`/`process_running`: `sysctl KERN_PROC_PID` start time + status; zombies report as
  gone (a zombie game process *has* exited), documented in-place.
- `physical_memory_mb`/`total_memory_mb` (`sysctlbyname hw.memsize`), `free_disk_bytes` (`statvfs` f_bavail —
  available to unprivileged user, matching the Windows `GetDiskFreeSpaceEx` semantic),
  `link_count` (`st_nlink`), `current_username`.
- `os_version`: `kern.osproductversion` — handles both "14.x" and the new "26.x" major numbering.
- `cpu_name`: `machdep.cpu.brand_string` with `hw.model` fallback (Apple Silicon has no brand string).
- `gpu_names`: IORegistry `IOAccelerator` scan via direct IOKit/CoreFoundation FFI (framework-linked).
- `open_url`: `/usr/bin/open` with std handles nulled. `recycle`: `trash` crate pinned to the
  `NsFileManager` delete method (no Finder/AppleScript permission prompt).
- `stop_inheriting_std_handles`: no-op — unix doesn't inherit handles the way Windows does; fds are
  controlled per-spawn with close-on-exec instead.

**Case folding — the one comparison helper.** `sys::fold_key` is now the single funnel for every
file-name/path comparison (documented in the facade: "do not add case comparisons elsewhere"):

- Windows: `RtlUpcaseUnicodeChar` per UTF-16 unit — the exact NTFS/`CompareStringOrdinal` simple 1:1 table
  (notably: `ß` does *not* become `SS`), unchanged from before.
- macOS: **NFD-normalize, then simple-uppercase per UTF-16 unit** — because APFS is
  normalization-insensitive, an NFC name and an NFD name are the same file, so bytes or case alone can't be
  the key. Multi-char expansions (`ß`→`SS`) and astral characters are left unchanged, matching the Windows
  table shape. It is not byte-exact APFS normalization (which excludes a few Unicode ranges) — harmless,
  because keys only ever compare against other keys from the same function, never against filesystem-reported
  canonical forms.
- Windows-domain data keeps Windows semantics everywhere: `windows_uppercase`/`windows_uppercase_units`
  compare names *the way NTFS would* on every OS — the right semantics for paths imported from Windows
  launchers, which is a property of the data, not the host. (`windows_uppercase_units` is `cfg(windows)`:
  unpaired surrogates can't exist in unix filenames and its only caller is Windows-only.)

`CLASSPATH_SEPARATOR` (`;`/`:`) lives here and is used by both classpath build sites (`installer.rs`,
`launch.rs`) — previously hardcoded.

### 2. `fs` split (stream 1)

`fs.rs` → `fs/mod.rs` (shared `write_atomic` + the portable test halves) + `fs/windows.rs` (verbatim-path,
ACL-copy, MAX_PATH, reparse-point logic — untouched) + `fs/unix.rs`:

- `write_atomic` shape unchanged: write temp in the same directory, then rename. On unix `rename_replace` is
  a plain `rename(2)` — atomic replacement with no sharing violations, so the Windows retry loop has nothing
  to wait out. `copy_existing_security` is a documented no-op (posix files get the creator's default mode,
  which is correct here).
- `extended_path` renamed to **`normalized_absolute`** everywhere (both platforms) — the old name described
  the Win32 mechanism, not the intent.
- `open_file_no_reparse`: `O_NOFOLLOW` (ELOOP on symlinks — tested).
- `final_path_by_handle`: `F_GETPATH`. Known limitation documented in-place: it's per-fd, so a hard link may
  resolve to a path outside the scanned tree. That direction fails *closed* (the scan treats it as not
  inside), which is the safe side for the trust boundary it serves.
- `free_disk_space` via `sys::free_disk_bytes` (f_bavail).

### 3. File locking — semantic change, documented (stream 1 acceptance item)

New `crates/core/src/filelock.rs`, used by the mrpack/auth/self-update locks and the download `.part`
exclusion. The module docs spell out both differences:

1. **flock is advisory.** Windows' `share_mode(0)` made the *open itself* fail; POSIX has no share modes, so
   exclusion comes from `std::fs::File::try_lock` (flock on macOS). Non-cooperating processes can still read
   or write the file. Practical guarantee is unchanged: ferro's lock files are only ever opened for writing
   by ferro itself, so the lock governs exactly the same cooperating population on both platforms.
2. **In-process exclusion is now explicit on every platform.** POSIX lock acquisition is per-fd, so a second
   lock on the same path inside one process can succeed where Windows would fail. ferro's
   operation/account/update locks are meant to be process-wide exclusive, so `filelock` layers a small
   registry (keyed by normalized absolute path) under the OS lock **on Windows too** — the tests are now
   deterministic across OSes, and Windows behavior is unchanged for cross-process cases.

`try_lock_file` returns `Ok(None)` for contention (callers keep their wait/retry loops) and `Err` only for
real I/O failures. Tests cover in-process exclusion, release-and-reacquire, and the cross-process probe
(spawned child).

### 4. Secrets — compile-time dev backend, real Keychain deferred (stream 0/1 decision)

`sys/macos.rs` `protect`/`unprotect` implement a **development-only** blob: reversible XOR obfuscation with a
`ferro-dev-secret-v1\0` magic prefix (never plaintext on disk), available only in debug builds or when
compiled with `FERRO_DEV_SECRETS=1` — same precedent as `FERRO_DEV_OFFLINE`. Release/production builds bail
loudly with a "port stream 4" error. Blobs written by Windows DPAPI are detected as foreign and fail with a
clear re-sign-in message rather than decrypting to garbage. Real Keychain-keyed storage is stream 4's design
work; this backend exists so account-store round trips and tests can run now without pretending to be secure.

### 5. Self-update unix handoff — real implementation, not a stub

Rather than bail, the relaunch handshake got a POSIX counterpart:

- The Windows named event `Local\ferro-update-<token>` becomes a **witness file**
  `update-confirm-<token>` next to the state path; `signal_handoff` creates it with `create_new` (atomic,
  idempotent — a double-signal is a no-op, same as SetEvent).
- `Handoff::wait` polls the witness file plus `child.try_wait` at 25 ms; `wait_for_exit` polls
  `kill(pid, 0)` (EPERM counts as alive — the process exists but belongs to another user).
- The updater unit tests pass on macOS unchanged.

Still deferred (per the scan's "explicitly deferred" section): `probe_staged` (no macOS binary health-check
story until the distribution format is decided) and `set_display_version` (registry-only concept) — both
compile as no-op/bail behind cfg, documented at their sites.

### 6. FFI wake handle (stream 6 piece pulled forward — needed for "ffi compiles")

`crates/ffi`: unix builds hand out a **self-pipe** instead of a Win32 event. `pipe()` + `FD_CLOEXEC` (macOS
has no `pipe2`); the write end is non-blocking so a core worker never stalls signalling a pipe nobody
drained. `ferro_poll` **drains before popping** the event queue — that ordering is what makes the
level-triggered pipe race-free (documented at `PipeWake::drain`). Fds are deliberately leaked at destroy,
same lifetime contract as the Windows handle (documented). The read fd is returned as the opaque `*mut
c_void` handle; the UI side (stream 6/UI spike) will `poll`/`kqueue` it — the spike report's coalesced
doorbell design fits this exactly.

### 7. CLI `ui_control` unix socket (provisional, stream 6)

`ferro ui …` connects to `$TMPDIR/ferro-ui-<pid>.sock` via `UnixStream` instead of `\\.\pipe\ferro-ui-<pid>`.
Deliberately provisional: the location must be findable without knowing which `--root` a window uses, and
`$TMPDIR` is the only per-user directory satisfying that; stream 6 owns the server side and may move it (e.g.
under the data root). Discovery without `--pid` scans the directory, mirroring the Windows pipe scan.

### 8. installer + shaderc cfg-outs (stream 0)

- `crates/installer`: the payload format (`archive.rs`, `args.rs`, `manifest.rs`) is platform-neutral and
  stays compiled everywhere; everything Win32 (`install`, `paths`, `registry`, `restart_manager`, …) is
  `#[cfg(windows)]`. `main.rs` is a thin cfg-split shell; the original program moved verbatim into
  `win.rs` (`win::real_main`). The unix binary prints that there is no installer on this platform yet and
  exits 1 — macOS installation is a deferred stream, no stub behavior. `windows-sys` target-gated in its
  Cargo.toml.
- `crates/shaderc`: same shape — original compiler in `#[cfg(windows)] mod imp` preserving the exact
  `main() -> Result<(), String>` termination semantics; unix stub explains HLSL/D3DCompiler is Windows-only
  and the Metal pipeline is the build-scaffolding stream's domain (it already landed:
  `scripts/macos/bundle.sh` et al. compile `shaders.metal` offline).

### 9. Cross-platform test infrastructure (`testutil.rs`)

Tests that simulate "another process holds this file" and "kill the game process":

- `HeldFile`: Windows opens with `share_mode(1)`; macOS uses **`chflags(UF_IMMUTABLE)`** (the user immutable
  flag blocks rename/delete/write, is owner-clearable, and needs no helper process or held fd — cleared on
  Drop); other unix falls back to chmod 0.
- `kill_process_tree`/`kill_launched`: Windows `taskkill /T`; unix kills the process group first
  (`kill(-pid)`) then the pid — the game spawn now uses `process_group(0)` on unix so this matches the
  Windows tree semantics.
- mrpack/auth/self_update/launch/api tests adopted these; the api test no longer shells out to `taskkill`.
- `auth` test twin for read-failure: chmod-0 instead of share-mode denial.
- `content` CompareStringOrdinal-ordering oracle split per platform (the ordering expectation is
  platform-fold-dependent; both directions assert the same *set*, and ordering follows the host fold).
- `launcher_import` test helper `temp()` canonicalizes its dir: **macOS `/var` is a symlink to
  `/private/var`**, which made every scanned root look like an external link and fail closed. (Whether the
  production spelling-check should also ignore OS-level aliases like `/var` is a real design question —
  flagged as stream 7 work, noted at the test.)

### 10. Smaller mechanical pieces (in-fileset, documented at their sites)

- `paths.rs`: default root `$HOME/Library/Application Support/ferro` on macOS; explicit divergence over
  cfg-stacking.
- `blocked.rs`: unix `downloads_dir` = `~/Downloads`.
- Game spawn: unix `process_group(0)`; `sh`-based fake game in `demo.rs` (`sh -c "sleep 45"` /
  `"sleep 3; exit 1"`), symlinks instead of junctions in demo fixtures — *minimal* demo changes only; the
  full demo port (java layout fixtures, crash text, update fixture layout) is stream 5.
- `safe_relative` (mrpack) and `config_relative_path` (launcher_import) normalize `\` → `/` on **all**
  platforms before component validation: pack/config paths are data authored on Windows, not host input —
  otherwise `mods\..\..\x` is one harmless component on unix and validation silently misses it. This is a
  small behavior change on Windows too (previously such entries were *already* rejected or accepted
  consistently because `\` is the separator there — normalizing first is equivalent there and correct here).
- `rules.rs`/java/launch: **untouched** except where compilation forced it — os-name switching is stream 2,
  Java layout stream 3.
- Dependencies: `libc` target-gated to unix (core + ffi), `unicode-normalization` and `trash` to macOS
  (core); `windows-sys` target-gated to windows (core + ffi + installer). Zero windows crates in the macOS
  dependency closure (confirmed independently by the licensing inventory in the scaffolding stream's report).

## Deviations from the scan (all deliberate)

1. **Stream 6 pieces pulled forward.** FFI pipe-fd wake and the CLI unix-socket client are nominally
   stream 6, but "ffi/cli compile for macOS" is stream 0's build skeleton, and a compiling-but-`todo!()`ing
   FFI wake would have been worse than the real thing. Both are implemented for real; the socket *location*
   is explicitly provisional pending stream 6's server-side decision.
2. **Self-update handoff implemented rather than compile-gated.** The scan allows "compiles and reports
   unsupported" for self-update. The witness-file handoff was small enough that the tests pass for real;
   only the distribution-format-dependent parts (probe, registry) stay deferred.
3. **Dev-secrets backend.** Not in the scan; necessary because account-store code is in the acceptance path
   (offline accounts are encrypted at rest). Compile-time gated, never plaintext, release builds refuse —
   it cannot accidentally ship as a security mechanism.
4. **launcher_import got real unix variants, not just cfg-outs** (`open_verified_source` with
   ELOOP/fstat/F_GETPATH, symlink-based junction test helper, fold-key path keys, `st_dev` volume-key stub).
   The scan assigns the *real port* to stream 7; what landed here is the minimum that keeps 70 of its tests
   meaningful on macOS. Windows-domain tests were cfg-gated rather than deleted, with stream-7 TODOs.

## Platform facts learned (worth knowing downstream)

- macOS `/var` is a symlink to `/private/var` — any canonicalize-vs-spelling comparison must decide whether
  OS aliases count (stream 7 design question, flagged in launcher_import).
- **APFS rejects invalid-UTF-8 filenames at the VFS layer with `EILSEQ`** — the "non-unicode file" scenario
  can't even be constructed on macOS (test gated).
- `chflags(UF_IMMUTABLE)` blocks rename/delete/write and is owner-clearable without a held fd — ideal for
  lock/held-file test simulation.
- macOS has no `pipe2`; CLOEXEC/nonblocking need fcntl after creation.
- `F_GETPATH` is per-fd, not per-inode: hard links may resolve outside the scanned tree (fails closed — safe
  direction).
- `std::fs::File::try_lock()` returns `Result<(), TryLockError>` (`Error(io)`/`WouldBlock`), flock-backed on
  macOS, per-fd — hence the in-process registry.
- Cross-building for Windows from macOS works fully with brew `mingw-w64` (windres + gcc linker): both
  `cargo check` and `cargo build` for `x86_64-pc-windows-gnu` are green — a cheap permanent parity gate.

## Follow-up punch-list for streams 2–7

For stream 2 (rules/natives): `rules.rs` os-name switch is untouched, as scoped; `sys::os_version` returns
sane macOS triples ready for the `osx` rules. Classpath separator already correct.

For stream 3 (java): nothing java-layout-specific was stubbed — java code compiles because the sys surface
is complete; the layout/exec-bit/download-key work is all ahead. `total_memory_mb`/`physical_memory_mb` are
real (preflight memory checks will be meaningful immediately).

For stream 4 (secrets): replace the dev backend in `sys/macos.rs::protect/unprotect` with Keychain-keyed
encryption. The foreign-blob detection already distinguishes DPAPI blobs and dev blobs by magic prefix —
keep that mechanism. Remember the compile-time gate `dev_secrets_override()` must go away entirely.

For stream 5 (demo): only the fake-game shell and symlink fixtures are done; java-layout fixtures, crash
text, update fixture layout per the macOS distribution decision remain. Verified working already:
`ferro demo $TMP/demo-verify --force` generates the full root (`20 instances, 258 catalog projects,
4 accounts`), `ferro --root $TMP/demo-verify list` shows the instances, and `account list` decrypts all four
offline accounts through the dev-secrets backend (debug build). The generated *content* is still
Windows-flavored in places (java layout, crash text) — that flavoring is stream 5's remaining work.

For stream 6 (FFI/CLI integration): decide the ui-control socket location with the UI spike (provisional:
`$TMPDIR/ferro-ui-<pid>.sock`); the FFI wake fd contract is settled — drain-then-pop, level-triggered,
leak-on-destroy documented.

For stream 7 (launcher import tail): `TODO(port stream 7)` markers in `launcher_import.rs` — st_dev-based
volume keys (currently a constant `"unix"` stub, so two mounts aren't distinguished), `/`-root refusal
policy, running-instance detection via lock files, OsStr-byte folding instead of lossy UTF-8 for non-UTF-8
names, spelling-check semantics for OS-level aliases (`/var`), and unix variants of the cfg(windows) tests
listed above. Diagnostics/preflight plumbing already has real sys data behind it.

Open issues / known limitations:

- The flock-based locks are advisory (documented) — unchanged practical guarantee, but worth re-checking if
  a future feature exposes lock files to non-ferro writers.
- `gc::key` internally normalizes separators to `\` even on unix; harmless because keys are built and
  compared only inside gc (documented at the site), but a future cleanup could make it host-shaped.
- The in-process lock registry keys on normalized absolute spelling without case folding; same-spelling
  access is universal inside ferro, so this is exact in practice (documented).
