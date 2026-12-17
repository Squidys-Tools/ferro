# Phase 1 report — streams 6+7 tail: FFI validation, ui-control contract, launcher-import unix policies

Streams: **Stream 6 remainder + Stream 7 tail** per `spike/reports/phase0-core-scan.md` §Stream 6–7 and the
follow-up punch-list in `spike/reports/phase1-core-platform.md`. Date: 2026-12-16.
Machine: macOS 26.6.2 arm64 VM, rustc 1.99.0 (`aarch64-apple-darwin` host; `x86_64-pc-windows-gnu` cross-checked).
Branch `t3/69a7f29f` (worktree), three commits on top of Wave 1's `da47f10`, not pushed.

**Status: complete.** Every punch-list item owned by this wave is landed and validated on macOS; Windows parity
is intact with **zero warnings** (not just zero errors) on clippy and check, with and without `--tests`.

| commit | contents |
|---|---|
| `1aacdde` | Stream 7 tail: launcher_import unix policies, diagnostics macOS strings |
| `ecf9b31` | FFI: validate the unix wake contract end-to-end |
| `a0cfc3d` | ui-control unix socket: settled contract + validated round trip |
| `3dabdd1` | Clippy/installer test-hygiene: zero warnings workspace-wide incl. tests, both targets |

---

## Acceptance matrix — exact commands and results

All run from the workspace root, macOS host unless noted. `$TMP` =
`/private/var/folders/jj/fwmm45ns4dz80954vdr61l2w0000gn/T/opencode`.

| acceptance item | command | result |
|---|---|---|
| core tests pass | `cargo test -p ferro-core` | **384 passed, 0 failed**, 3 ignored (baseline was 376; the delta is the new unix test variants) |
| launcher_import suite | `cargo test -p ferro-core launcher_import` | **78 passed**, 0 failed, 1 ignored (the lock-holder child entry point, spawned not run) |
| `libferro.dylib` builds | `cargo build -p ferro-ffi` | builds clean; artifact `target/debug/libferro.dylib` |
| wake harness passes | `cargo test -p ferro-ffi` | **5 passed, 0 failed** incl. the dlopen-level test against the real artifact |
| ui-control round trip | `cargo test -p ferro-cli` | **7 passed, 0 failed** — the real `ferro` binary drives `state`/`click`/`widgets` against the reference server |
| diagnostics bundle redacted | manual run (below) | real zip builds on macOS: `macOS 26.6.2 (aarch64)`, `Apple M4 Pro (Virtual)`, `AppleParavirtGPU`; `%USERPROFILE%` + `<redacted-user>` present, **0** username leaks |
| preflight facts plumbed | `cargo test -p ferro-core preflight` | **21 passed**; memory/disk facts come from real sys impls (`Apple M4 Pro` hardware strings visible in diagnostics) |
| localtime | empirical `libc::localtime_r` probe | matches system `date` exactly (PST); `cargo test -p ferro-core saves` **8/8** |
| Windows parity, clippy | `cargo clippy --workspace --target x86_64-pc-windows-gnu` | **0 warnings** |
| Windows parity, test code | `cargo check --workspace --target x86_64-pc-windows-gnu --tests` | **0 warnings, 0 errors** |
| macOS clippy, everything | `cargo clippy --workspace --tests` | **0 warnings, 0 errors** |
| demo smoke | `ferro demo $TMP/demo-s67 --force` + `ferro --root … import list` | root generates (20 instances, 258 catalog projects, 4 accounts); import list shows unix external links with correct `(approval needed)` reporting |

---

## The ui-control socket contract (the deliverable for the Odin UI stream)

Wave 1 chose `$TMPDIR/ferro-ui-<pid>.sock` provisionally; this wave **settles** it. It is the only location
that is simultaneously per-user, root-independent (the CLI driving a window does not know that window's
`--root`), and discoverable by directory scan — mirroring the Windows `\\.\pipe\ferro-ui-<pid>` scan semantics.
The full server-side contract, validated by `crates/cli/tests/ui_harness/mod.rs` (the reference implementation
the Odin UI mirrors):

1. **Path**: `<TMPDIR>/ferro-ui-<pid>.sock` where `<pid>` is the UI process id, decimal. `TMPDIR` per
   `std::env::temp_dir()` (the env var, per-process). Fallback if unset: `/tmp` — same rule the CLI uses, so
   both sides always agree.
2. **Bind discipline**: unlink any pre-existing file at the path *before* `bind` (a crashed previous run
   leaves the inode behind; `bind` would fail with `EADDRINUSE`). Unlink again on orderly shutdown. Do not
   `fchmod`/`chmod` the socket — access control is the directory plus peer credentials (below).
3. **Peer verification**: before reading a single byte off an accepted connection, call
   `getsockopt(fd, SOL_LOCAL, LOCAL_PEERCRED, &xucred, &len)` and require `xucred.cr_uid == getuid()`.
   Non-matching or unverifiable peers: close immediately, never serve. Validated present and correct on
   macOS (`cr_groups`/`cr_uid` in `xucred`); `libc::getpeereid` exists as a fallback spelling. This is
   defense in depth — the macOS per-user `$TMPDIR` is already `drwx------` — but it is cheap, and it keeps
   the guarantee if ferro ever runs with a customized/shared `TMPDIR`.
4. **Framing**: one JSON object per line (`\n`-terminated) in each direction; exactly one reply line per
   request line, in order. The protocol is byte-identical to the Windows pipe's, so all existing CLI
   parsing carries over unchanged. Requests: `{"op":"state"}`, `{"op":"widgets"}`,
   `{"op":"click","name":…,"double":bool}`, `{"op":"focus","name":…}`, `{"op":"type","text":…}`,
   `{"op":"key","key":…,"ctrl":bool,"shift":bool}`. Replies: `{"ok":true, …}` or
   `{"ok":false,"error":"…"}`. Unparseable lines get `{"ok":false,"error":"bad request"}` and the connection
   stays up. Recommended server hardening: cap a single line at 64 KiB and close overlong lines — the UI
   decides; the CLI never sends anything near that.
5. **Connections**: the CLI opens one connection per command (write one line, read one line, close). The
   server must not assume this: it accepts concurrent connections and multiple sequential requests per
   connection, each answered in order.
6. **Discovery semantics**: clients scan `<TMPDIR>` for `ferro-ui-*.sock`, parse the pid, sort. Zero sockets
   → "no ferro-ui window is running"; exactly one → use it; several → error listing the pids, user picks with
   `--pid`. Stale sockets (crashed server) are *not* filtered at scan time: connecting to one fails fast
   with `ECONNREFUSED`, which the caller surfaces as a connection failure. Validated by tests
   `discovery_errors_are_helpful` / `cli_drives_a_control_socket_end_to_end` in
   `crates/cli/tests/ui_roundtrip.rs`.
7. **sun_path budget**: `sun_path` is 104 bytes on macOS. Stock `$TMPDIR` + the socket name is ~75 bytes —
   comfortable. A user-customized `TMPDIR` can in theory exceed it; `bind` then fails loudly at UI startup,
   which is correct (no truncation, ever).
8. **Several windows**: indistinguishable except by pid, exactly as on Windows. Nothing in the contract
   depends on the data root.

Client-side pieces factored for testability in `crates/cli/src/ui_control.rs`: `scan_socket_pids(dir)`,
`call_at(path, request)`. Unit tests cover protocol shape and scanning; integration tests cover everything
harness-level (the earlier attempt to `#[path]`-include the harness from inline unit-test modules hit a
rustc path-resolution quirk through nested inline modules — harness-dependent tests live in `tests/`, don't
retry the other arrangement).

## FFI wake contract recap (validated, unchanged since Wave 1)

`crates/ffi/src/lib.rs` + `crates/ffi/tests/wake.rs` (5 tests, incl. one that `dlopen`s the actual
`libferro.dylib` artifact):

- `ferro_wait_handle` returns the pipe's **read end** as a fd cast through the pointer. The UI waits on it
  with `poll`/`select`/`kevent` (Odin: whatever the event loop picks — it is a plain level-triggered fd).
- `signal` writes one byte to the write end, which is `O_NONBLOCK`: a full pipe is already readable, which
  *is* the signal, so `EAGAIN` is success and a core worker never stalls.
- `ferro_poll` **drains-then-pops**. This ordering is the race-free one: a write landing between drain and
  pop either belongs to an event the pop still sees, or stays in the pipe as one spurious-but-harmless
  extra wakeup. Reverse order could sleep with events pending.
- Level-triggered while queued: as long as ≥1 event sits unpopped, the fd reports readable. After a full
  drain the pipe goes **quiet and stays quiet** (the busy-loop regression test).
- Both fds are `FD_CLOEXEC` (set via `fcntl` — macOS has no `pipe2`); games never inherit them.
- `ferro_destroy` **leaks** the pipe pair deliberately: closing fds a UI thread may still be polling is a
  use-after-close race. One handle/pipe pair per process, documented.
- `crate-type = ["cdylib", "rlib"]` in ferro-ffi so integration tests can link the same code; the shipped
  artifact is unchanged (`libferro.dylib`).

## Stream 7 item-by-item landings

All in `crates/core/src/launcher_import.rs` unless noted; 8 new unix test variants at the end of that file
(~line 5500+).

- **`volume_key`**: was the constant `"unix"` stub (two mounts indistinguishable). Now the device's
  `(major, minor)` pair via `libc::major`/`libc::minor` on `MetadataExt::dev()` — real per-volume identity,
  so cross-device external links are detected correctly on macOS. Note `libc::major` takes the platform
  `dev_t` (i32 on macOS) while `dev()` returns u64 — the cast is intentional, documented at the site.
- **`is_volume_root`**: unix version is exactly `/` (there is no per-volume root spelling on unix; mount
  points are plain directories — the volume key, not the path shape, carries device identity).
- **`user_root_paths` / `system_root_paths` / `forbidden_target_reason`**: refuse linking to `/`, `/Users`,
  `$HOME`, `/System`, `/Library`, `/private`, `/usr`, `/bin`, `/sbin`, `/Applications`, `/opt` — a symlink
  pointing at any of these is never a game-file link and copying through it would be catastrophic.
- **OS aliases in `uses_reparse_path`**: macOS ships `/var → /private/var` (and `/tmp`, `/etc`) as
  root-owned symlinks directly under `/`. These are *spelling*, not indirection — treating `$TMPDIR`
  (`/var/folders/…`) as crossing a reparse boundary would poison every temp-rooted scan. Root-owned aliases
  directly under `/` are expanded (`is_os_alias`/`expand_os_aliases`); user-created symlinks still count as
  reparse points everywhere else. Validated on the real machine: scans spelled through `/var` behave
  identically to the canonical `/private/var` spelling, and the earlier `temp()` canonicalize hack in tests
  is **gone** — all 78 launcher_import tests pass on the alias-spelled temp paths.
- **Running-instance detection** (`posix_file_locked` / `game_instance_running`, `InstanceInUse` error
  marker wired into `prepare_import_inner`): unix copies never fail with sharing violations, so without
  this a world would be copied while the game writes it. The probe is `fcntl(F_GETLK)` on
  `<gamedir>/session.lock` plus `saves/*/session.lock`, because java's `FileChannel.lock()` (what Minecraft
  uses) takes POSIX byte-range locks — ferro's own `flock` locks would not necessarily see them (verified
  empirically on macOS: `flock`/`fcntl` locks **do** interact here, `F_GETLK` reports type 3=`F_WRLCK` when
  conflicting, 2=`F_UNLCK` when clear; regardless, `fcntl` is the correct probe because it is the lock
  protocol the *game* uses). Probe failures fail open, mirroring preflight's "unknown facts skip their
  check" rule. The test spawns a child (`posix_session_lock_holder`, `#[ignore]` entry point) that takes a
  real POSIX byte-range lock exactly the way java does, and asserts the probe sees it.
- **`path_key` byte folding**: non-UTF-8 names no longer go through lossy UTF-8. New
  `sys::fold_key_bytes` (`crates/core/src/sys/mod.rs`) folds raw `OsStr` bytes — ASCII-case folding per the
  documented APFS rule — so comparisons are exact for arbitrary byte names. (APFS itself rejects invalid
  UTF-8 in practice, but the comparison layer no longer depends on that.)
- **Diagnostics macOS strings**: `os_version_string` cfg-split in `crates/core/src/diagnostics.rs`;
  validated end-to-end — the real zip bundle builds on macOS containing `macOS 26.6.2 (aarch64)`,
  `Apple M4 Pro (Virtual)`, `AppleParavirtGPU`, and username redaction is intact (`%USERPROFILE%` literal
  + `<redacted-user>` markers present, zero occurrences of the actual username).
- **Preflight wiring**: no work needed beyond Wave 1 — `total_memory_mb`/`physical_memory_mb`/disk facts
  were already real sys implementations. Verified: 21 preflight tests plus the `core::tests::launch_check_*`
  series pass, including the exact-custom-java, metadata-cache and dependency-reconciliation cases.
- **localtime**: `saves` backup stamps use `libc::localtime_r`; verified bit-exact against system `date`
  (`2026-12-16 19:06` / `19:06 PST`); all 8 saves tests pass.
- **CLI display paths** (stream 7 adjacent, pre-existing hole): `import list`'s Windows-separator
  normalization test was not cfg-gated and failed on macOS (Wave 1 ran only ferro-core tests). Now
  `cfg(windows)` with a unix variant (`import_list_displays_unix_paths_unmodified`) asserting unix paths
  pass through byte-identical.

## Installer test-infrastructure fix (pre-existing Wave-1 hole, fixed here)

`cargo clippy --workspace --tests` on macOS failed before any of this wave's work: `util.rs` (cfg-windows)
held `temp_test_dir`, which the platform-neutral `manifest.rs`/`archive` tests import — so the whole
installer test surface was broken off-Windows. Fixed by splitting the platform-neutral helper into
`crates/installer/src/testutil.rs` (`#[cfg(test)]`, no platform gate) and gating the genuinely Win32-only
integration test `crates/installer/tests/cwd_removal.rs` with `#![cfg(windows)]`. Result: installer tests
now compile and pass on macOS (10 passed), and the same lint run is clean. Also fixed, same pass:
`MutexGuard`-across-await in the auth pkce test (restructured so the guard is provably dropped before the
await), non-octal `from_mode(0)` → `0o0`, redundant struct-update in a `ContentManifest` literal, useless
`PathBuf::from(temp_dir())` conversion, `sort_by` → `sort_by_key(Reverse)`, and the clippy
`unnecessary_cast` pair in `posix_file_locked` (the i16 cast is a same-type no-op on macOS but required on
unices where the flock typedefs differ — `#[allow]` with a comment, not deletion).

## Deviations / judgment calls

- **`#[allow(clippy::unnecessary_cast)]` rather than dropping the cast** at the two `fcntl` sites: correct
  on macOS today, wrong on the next unix. Documented at both sites.
- **Probe fails open** for running-instance detection: a locked-file probe that errors must never block an
  import — consistent with preflight's unknown-facts rule. The failure mode is the same as Windows'
  behavior when the lock file can't be read.
- **`crate-type` gained `rlib`** in ferro-ffi purely for test linkage; artifact byte-shape unchanged.

## Remaining TODOs handed to downstream streams

- The **Odin UI side** of ui-control: implement the server per the contract above (`ui/control.odin` unix
  branch). The reference harness in `crates/cli/tests/ui_harness/mod.rs` is the executable spec — when in
  doubt, match it.
- FFI wake handle consumption in the Odin event loop (`poll`/`kevent` on the read fd; drain semantics are
  inside `ferro_poll`, the UI only waits).
- Not in scope here and untouched, per the wave split: java layout/exec-bit (stream 3), rules os-switch
  (stream 2), demo content flavor (stream 5), Keychain secrets backend (stream 4). The `dev_secrets`
  compile-time gate is still in place exactly as Wave 1 left it.
- `Launcher_in_use` UX copy on the CLI for `InstanceInUse` is minimal; the UI stream should surface it as a
  first-class dialog.
