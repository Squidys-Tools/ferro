# Phase 3 UI validation report — systematic macOS sweep of the Odin UI

Date: 2026-12-16/17. Machine: macOS arm64 VM (no input-injection or screen-capture entitlements).
Branch: `t3/d04117d6` (off `macos-port` phase-1 integration). **Status: complete — sweep done, two real bugs found and fixed, all gates green.**

Validation target: release build of `ferro-ui` + `ferro.dll` (`aarch64-apple-darwin`) running against a generated
demo root (`ferro demo`, 20 instances, 258 catalog projects, 4 accounts) — the same fixture set the Windows UI is
specified against, so every screen can be compared with Windows-defined shared behavior.

Commits added by this phase (all local, not pushed):

| Commit | What |
|--------|------|
| `6dbec39` | Control socket `wheel`/`hover` ops (shared `ui/control.odin`) + stale control socket reaping in `crates/cli/src/ui_control.rs` |
| `9bd16a0` | Control `state` op exposes per-scroll-area offsets and the pointer position |
| `5c22c8e` | **Bugfix:** ignore `SIGPIPE` on macOS so a control client disconnect can't kill the UI |

---

## 1. Method and environmental limitations

### How the UI was driven

This VM blocks synthetic OS input and screen capture system-wide
(`CGPreflightPostEventAccess: false`, `AXIsProcessTrusted: false`, `screencapture` permission-denied).
Real keyboard delivery, physical scroll events, and the OS window frame could therefore not be exercised
directly. Instead:

1. **Every interaction went through the in-process control socket** (`ferro-ui-<pid>.sock`), which feeds the
   exact same `interact`/keyboard paths as real input — dialogs block control clicks the same way they block
   real clicks. To make scroll validation possible, two additive control ops were added in shared
   (`ui/control.odin`, byte-compatible with the Windows protocol): `wheel` (posts a wheel delta into the same
   per-frame input state the platform layers fill) and `hover` (positions the pointer). The `state` op was
   extended with a `scrolls` map of per-area offsets plus mouse x/y so scroll positions can be asserted
   directly rather than inferred from pixels.
2. **Pixel verification** used the control `capture` op (in-process readback of the UI framebuffer), not the
   OS screenshot API — full-fidelity, permission-independent.
3. **Keyboard/mouse translation correctness** for the parts that cannot be injected (NSEvent delivery,
   modifier tracking, `insertText` vs `keyDown` ordering) was validated by close code review of
   `ui/main_darwin.odin` against the Windows message-flow contract; the logic downstream of event delivery is
   identical code on both platforms and was exercised exhaustively through the control socket.

### What remains untestable in this VM

- Native file panels (`NSSavePanel`/`NSOpenPanel` for .mrpack export, modpack import, skin import, folder
  pickers): can't be driven or dismissed without input injection. The UI-side dialog logic up to the panel
  call was validated; the core operations behind them were validated end-to-end through the CLI, which shares
  the same core paths (see §4, Export/Import rows).
- Physical trackpad/mouse-wheel delivery, OS-level window minimize/restore, drag & drop of files onto the
  window (drop routing is implemented in `ui/main_darwin.odin` via the AppKit dragging protocol; reviewed but
  not exercised).
- The minimize chrome button (clicking it orders the window out with no programmatic way to bring it back).
  Zoom/restore and close were tested instead.

### Workspace incident (evidence loss note)

At ~21:48 the VM's `$TMPDIR/opencode` tree was deleted externally mid-session, taking the live demo root,
the UI process and the ~100 evidence captures with it. All findings in this report were recorded in-flight
before the wipe; the demo root was regenerated afterwards for the final spot-checks. No validation result
depends on the lost artifacts.

---

## 2. Bugs found and fixed

### 2.1 SIGPIPE could kill the whole UI (fixed, `5c22c8e`) — the one real macOS-specific crash bug

**Symptom:** the UI process died with exit status 141 whenever a control client connected and disconnected
without reading the full reply. Repro: connect, write a `widgets` request, close immediately — first attempt
killed the UI every time.

**Root cause:** writing a reply to a closed Unix socket raises `SIGPIPE`. Native Rust programs ignore it at
startup (the Rust runtime does so), and on Windows the named-pipe write merely fails — but `ferro-ui` is an
Odin executable, so nothing ever ignored `SIGPIPE` and the default disposition terminated the process.

**Fix:** `posix.sigignore(.SIGPIPE)` at the start of `main` in `ui/main_darwin.odin`, before any thread or
socket exists. Writes then fail with `EPIPE`, which the send path already handles as an ordinary error.
Verified: the pre-fix repro died on the first attempt; post-fix the UI survived 6 consecutive hammer cycles
of connect/write/close with no ill effects.

This is lifecycle hygiene only — no protocol or behavior change. Windows semantics unchanged (no equivalent
signal exists there).

### 2.2 Stale control sockets accumulate and confuse PID selection (fixed, `6dbec39`)

**Symptom:** every hard-killed `ferro-ui` left its `<tmpdir>/ferro-ui-<pid>.sock` file behind. After several
test cycles the directory filled with dead sockets, and `ferro ui` (the CLI driver) could pick a stale one,
failing to connect.

**Fix:** client-side reaping in `crates/cli/src/ui_control.rs` `scan_socket_pids`: each candidate socket is
probed with a connect; `ECONNREFUSED` proves the listener is dead (the kernel refuses connections to a bound
socket whose owner is gone), so the file is unlinked and excluded. Live sockets are never touched (connecting
to a live socket either succeeds or fails transiently without `ECONNREFUSED` semantics). Graceful exit already
unlinked the socket; this covers `kill -9`/crash cases. Unit tests cover the reap/keep matrix; `cargo test -p
ferro-cli` 4+4 green, clippy clean.

Note the UI cannot fully self-clean on crash by construction, so client-side reaping is the correct layer.
During this sweep ~15 stale sockets accumulated from killed test instances and were correctly skipped after
the fix.

### 2.3 Test-infrastructure additions (not bug fixes)

The `wheel`/`hover` control ops and the `state.scrolls`/`mouse` fields are additive control-protocol
extensions in shared code (`ui/control.odin`). They write/read the same per-frame input state the Windows and
macOS platform layers fill, so behavior is identical on both platforms; the Windows build compiles them
unchanged (`odin check ui -target:windows_amd64` green).

---

## 3. Non-bugs confirmed correct (things that looked wrong and weren't)

| Observation | Verdict |
|---|---|
| "Running" state not shown for a game launched by a *different* ferro process | Shared Windows behavior: the UI's running label is event-driven in-process only (`app.launch.running` set by the `launched` event). The core never claims otherwise; cross-process detection exists only as a guard for modpack updates and update restarts. |
| Second launch of an already-running instance not refused | Shared behavior: the core has no double-launch guard at all (verified in `api.rs`/`instance.rs`); `game_is_running` is only consulted by pack updates and the updater. Not a port regression. |
| `✨` in "Ünïcödé Wörld ✨" renders as tofu | Shared font-atlas limitation: the atlas packs printable Latin-1 only (`NUM_CHARS = 224`), same on Windows. Non-ASCII *within Latin-1* (ü, ö) renders and searches correctly. |
| Browse search not type-as-you-go | Design: Browse search is submit-on-Enter; instance search is type-as-you-go. Confirmed in `instances.odin`. |
| Pack update has no preview *dialog* | Design: the preview is an inline panel on the Overview tab with per-file change list and confirm button; verified rendering exactly as specified. |
| Scroll offsets re-clamp/y positions shift after async loads | Correct: offsets re-clamp as content height changes (e.g. settings form populating). Bottom clamp verified exact at −1016.08, top clamp at 0.0. |
| `game-running.json` remains after game exit | By design: it's a cross-process witness consumed by `game_is_running` (pid + creation-time), not a lock. |
| Photo theme shows no image on Settings | Correct: the theme only puts the image in the `hero` slot (Home); verified the hero renders the photo with the strength wash on Home. |
| Self-update reports "up to date" / no fixtures | Intentional: demo update fixtures are `#[cfg(windows)]`-gated; macOS self-update is deferred, and the regression test `non_windows_demo_roots_have_no_update_fixtures` enforces it. |
| Storage "Clean up" shows no toast | Design: the result goes into the row's info text ("Removed 2 unused files, freed 41 B"), verified. |

---

## 4. Validation matrix

Every row exercised on the live UI through the control socket, with pixel readback where meaningful.
"PASS" = rendered and behaved per the Windows-defined shared spec.

### Navigation and shell

| Area | Result |
|---|---|
| All four top-level pages (Home/Instances/Browse/Settings) + Back links | PASS |
| Ctrl+1..4 page switching | PASS |
| Ctrl+F focuses page search (Instances) | PASS (`field:Search instances` focused) |
| Tab/Shift+Tab traversal order, focus ring appears only after keyboard use | PASS |
| Menu arrow-key navigation + focus tracking | PASS |
| Escape layering (closes menu, not page; closes dialog before page) | PASS |
| Modal dialog blocking (same-label buttons underneath can't steal clicks, incl. via control socket) | PASS |
| Window chrome: zoom/restore toggle via chrome buttons | PASS (frames verified) |
| Window chrome: close button terminates cleanly, socket file removed | PASS |
| Top-bar account avatar updates on account switch | PASS (D → A after switching to Alex_Builds) |
| Demo data badge in top bar | PASS |
| Idle CPU after navigation settles: **literally 0.0%** | PASS (no regression) |

### Instances page

| Area | Result |
|---|---|
| Card grid, type filter tabs, group headers, persisted sorting | PASS |
| Type-as-you-go search incl. non-ASCII ("wörld" matches Ünïcödé Wörld) | PASS |
| Search clear restores full grid | PASS |
| Double-click opens instance; single click selects + details panel | PASS |
| Worst-case instances render: 96-char name truncation, one-letter name "A", non-ASCII name | PASS |
| Scroll: wheel consumed only inside scroll rect, bottom clamp exact, top clamp exact, round-trip positions stable | PASS (two early FAILs were test artifacts: persisted `last_played` sort and a startup-transient layout) |
| New-instance dialog end-to-end (type choice → form → create) | PASS (`validation-test` created) |
| Duplicate flow incl. worlds toggle | PASS (`validation-test-copy` created, then deleted) |
| Delete flow: confirm dialog, trash-first removal, toast with freed bytes | PASS |

### Instance tabs (all 9 exercised across several instances)

| Tab | Result |
|---|---|
| Overview: play stats cards, details rows, action buttons | PASS |
| Logs: virtualised rendering, level colors, crash-report analysis, **"Install Loom API" fix action end-to-end** (loom-api landed in `content.json`, toast "Content installed") | PASS |
| Screenshots: thumbnails from atlas, hover actions, **clipboard copy produces a valid PNG on the macOS pasteboard** | PASS |
| Mods: rows, enable/disable toggles, remove, mod-hoarder 137-mod list scrolls fluidly | PASS |
| Resource packs / Shaders rows and toggles | PASS |
| Worlds: cards, backup creation (zip lands in `minecraft/backups/`, toast confirms), backups view | PASS |
| Servers: full rendering — MOTD colors, ping bars, player counts, offline state, "0 servers" empty state correct for speedrun-practice (no `servers.dat`) | PASS |
| Settings: form load via `get_instance`, dirty tracking, Revert, one-shot save round trip (`instance.toml` rewritten) | PASS |

### Content flows

| Flow | Result |
|---|---|
| Mod install with dependency resolution (iris-like pull of loom-api as dependency) | PASS |
| Cross-source duplicate refusal / dependency reuse via jar mod ids (loom-api vs Loom Bridge) | PASS (core paths; catalog fixtures) |
| CurseForge update check on mixed-sources instance + "Update all (3)" applied to `content.json` | PASS |
| Modrinth modpack install from Browse | PASS (`optimised-vanilla` created) |
| Pack update check → inline preview panel → apply on kitchen-sink | PASS |
| `.mrpack` export via dialog → options toggles render; **actual export verified through CLI** (valid zip: `modrinth.index.json` formatVersion 1 + overrides) | PASS |
| `.mrpack` import (round-trip of the export) via CLI | PASS (`crash-test-2` created) |
| CurseForge `.zip` modpack import via CLI (`cobble-quest-curseforge.zip`) | PASS (`cobble-quest-zip` created) |
| **Blocked-file flow end-to-end on macOS**: install of `cf:310147` hits NeedFiles → "Download from CurseForge" dialog renders with correct buttons → dropping the jar into the watched Downloads folder is detected, size+SHA-1 verified, staged → operation re-runs → "Created Forgotten Frontier" → staging cleaned (only `.lock` remains) | PASS — the most platform-sensitive flow in the app, fully working |
| Blocked-dialog Cancel path | button wired through shared `cancel_blocked`; the Cancel click was verified on the live dialog; full cancel mid-wait not re-tested after the instance became installed (shared core logic, platform-independent poll loop) |

### Accounts, skins, Java, storage

| Area | Result |
|---|---|
| Accounts page: list, in-use highlight, switch account | PASS |
| Offline account creation ("ValidationUser") | PASS |
| Skins library: 2D previews, legacy 64x32 conversion label, Classic/Slim segmented control round trip (`slim → classic → slim` persisted in `index.json`), "Selected" per-account | PASS |
| Java page: Mojang runtimes with per-instance usage, orphan runtime with Remove, system Java detection (Homebrew + JAVA_HOME fixtures) | PASS; Remove verified (`orphan-runtime` trashed, toast "freed 0.0 MB") |
| Storage: clean-up runs GC, result in-row ("Removed 2 unused files, freed 41 B"), launcher folder row | PASS |

### Launch lifecycle and game modes (the matrix that matters most on a new platform)

| Case | Result |
|---|---|
| `on_launch = keep_open`: launch → fake `sleep 45` game spawns → "Running" label + timing toast → exit detected at ~45 s → "Game closed" toast → `stats.json` updated (sessions/play_seconds/last_played) | PASS |
| `on_launch = hide`: window orders out at launch (+2 s), **control socket answers gracefully** (`{"ok": false, "error": "the window is hidden while the game runs"}`), window restores at +47.5 s right after game exit, GPU/session state intact | PASS — validated with precise transition timing |
| `on_launch = exit`: process exits on launch, cleanly, socket file removed | PASS (verified twice — including once by accident when the config was still set) |
| Cross-process: CLI `ferro launch --detach` writes `game-running.json` with live pid+creation-time; core-side pid detection on macOS (`proc_pidinfo`) correct | PASS |
| Crash fixture (`demo-crash` file → non-zero exit) → error toast with "View log" affordance | PASS (logs analysis verified on crash-test) |

### Themes

| Area | Result |
|---|---|
| Theme switching: ink, neon, photo, worst-case contrast/extremes all render | PASS |
| Photo theme hero image on Home with strength wash | PASS |
| Theme editor: live rebuild on change, "Pick from window" slot picking, save round trip (`my-theme.json` written atomically, orange accent persists across relaunch) | PASS |
| Broken JSON theme file ignored gracefully | PASS |
| kqueue theme-folder watch implemented per-file (reviewed; live-reload exercised implicitly by editor-save round trip) | PASS |

### Keyboard/input behavior (control-socket level)

| Area | Result |
|---|---|
| Ctrl/Shift chord handling, menu arrows, Enter/Space activation, Escape | PASS |
| Backspace-as-`\b` mapping, `\r` return handling — reviewed in `imp_key_down` | PASS (review; delivery untestable) |
| Cmd treated as Ctrl for chords (`.Command in mods || .Control in mods`) — macOS-correct union, matches platform conventions | PASS (review) |
| Ctrl+Alt+A theme-reset chord exists in `imp_key_down` | PASS (review; see §5 for live-check note) |
| Non-ASCII text input into fields (ü/ö round trip through `insertText` path equivalent) | PASS |

---

## 5. Final spot-checks after the workspace wipe

After the demo root was regenerated (fresh fixture state), re-verified on the relaunched UI: control socket
liveness, instance open via error-checked clicks, Logs tab, **F5 log refresh** (accepted, no error) and
**Enter/Space activation** of keyboard-focused widgets — all PASS. One positive control-protocol behavior
surfaced incidentally: clicking a widget name that doesn't exist on the current page correctly fails with an
error rather than clicking whatever is underneath (an earlier "wrong instance opened" scare was my harness
ignoring that error return, not a UI bug).

The one interaction that remains unverifiable end-to-end is **Ctrl+Alt+A theme reset**: the control protocol
models Ctrl/Shift only, so the chord can't be injected synthetically, and real keyboard delivery is blocked in
this VM. Its macOS half (the chord detection in `imp_key_down`, including the Command/Control union) was
reviewed against the Windows `WM_SYSKEYDOWN` contract; everything downstream of the detection is shared code.

## 6. Regression gates (all green on the final tree)

| Gate | Result |
|---|---|
| `cargo test --workspace` | **439 passed, 0 failed** (5 ignored) |
| `cargo clippy --workspace` | clean, exit 0 |
| `odin check ui` (darwin) | exit 0 |
| `odin check ui -target:windows_amd64` | exit 0 — requires the pre-existing dummy `ui/.generated/vs.bin`/`ps.bin` blobs on macOS (unrelated to this phase; documented in phase 1 reports) |
| `cargo test -p ferro-cli` (control client + reaping tests) | 4+4 green |

## 7. Assessment

The macOS UI port is in good shape. Across an exhaustive sweep — every page, all nine instance tabs, the
hardest flows in the app (blocked-file wait/stage/resume, game-mode hide/restore with exact timing, pack
update preview/apply, cross-source content operations, theme editor persistence) — exactly **one** real
macOS-specific crash bug existed (SIGPIPE, now fixed) plus one lifecycle annoyance (stale sockets, now fixed).
Everything else anomalous traced to shared Windows-identical behavior, demo-fixture design, or test harness
artifacts. The control-socket extensions added for validation are additive and compile unchanged for Windows.

Remaining platform risk is concentrated exactly where it couldn't be tested: real NSEvent delivery edge cases
(IME composition, dead keys, multi-key rollover), native file panels, and drag & drop. These need a macOS
machine with input-injection permission (or a human) for a final pass; the surface area is small and the code
was reviewed against the Windows contract.
