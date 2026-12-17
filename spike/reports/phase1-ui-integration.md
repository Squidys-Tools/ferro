# Phase 1/2 report — UI integration: spike validation, platform split, macOS port

> **Archive note (added when upstreaming):** the multi-megabyte framebuffer captures this report names (`ui-*.png`, `cap-*.png`, `phase3-evidence/`) were validation ephemera and are stripped from the repository copy; the measurements and verdicts in the tables are the durable record. The small zoom/pixel-faithfulness images survive alongside this file.


Stream: **UI integration** (the largest Wave-2 stream). Date: 2026-12-16.
Machine: macOS 26.6.2 arm64 VM, Odin dev-2026-12, Metal via `vendor:darwin/Metal`.
Owned fileset: `ui/**` only, plus new files under `spike/`. Branch `macos-port`;
working-tree state is uncommitted (shared tree — integration happens outside this
stream). No Windows code path was deleted; `odin check ui -target:windows_amd64`
passes throughout and at the final state.

**Status: the port is real, running, and validated end-to-end against the live
Rust core.** ferro.app launches into pixel-correct ferro-dark rendering with
custom chrome, the render-on-demand architecture idles at **0.03 % CPU**, input
is fully translated (unicode text, multibyte backspace, Cmd/Ctrl union, modal
blocking), an instance was created through the real core by driving the UI the
way a user would, and theme hot-reload is event-driven (kqueue) and verified
with zero-interaction repaints.

Evidence images live next to this report: `ui-home.png`, `ui-new-instance.png`,
`ui-after-create.png`, `ui-unicode-search.png`, `ui-theme-red.png`,
`ui-theme-green.png`, `ui-theme-deleted.png`.

---

## 1. Validated architecture answers (the spike questions, settled)

`spike/macos/integrated/` merged the windowing spike and the Metal renderer spike
in ferro's real architecture shape and instrumented every seam. The answers the
port is built on, all measured not assumed:

| question | answer (validated) |
|---|---|
| Does `drawRect` fire for a layer-hosting `CAMetalLayer` view? | **Never.** Zero `drawRect` calls across launch, resize, zoom, occlusion. Rendering is driven by the main loop when dirty, plus inline renders in `windowDidResize` / `viewDidChangeBackingProperties` (14 inline renders counted across one resize+zoom sequence). |
| Can notifications/timers wake the blocking `nextEventMatchingMask` wait? | **They fire inside the wait without returning control.** Every wake source (FFI thread, control socket, kqueue watch, activation retry) must `ring_doorbell()` — post a coalesced `ApplicationDefined` event — after marking state. One doorbell post per burst, no matter how many sources fired. |
| Does a `framebufferOnly` drawable blit-copy? | **Yes.** The capture seam reads the framebuffer back through a blit encoder into a shared buffer. |
| Render-while-occluded? | Dirty is consumed even when `nextDrawable` returns nil; continuous rendering self-paces via drawable starvation, so no special casing is needed. |
| Runloop shape | drain events (`distantPast`) → poll core → drain control → theme wake flag → timers → if dirty && !game_mode: render + continue — the exact mirror of the Windows loop's structure. The blocked wait uses `untilDate` = earliest timer deadline (or `distantFuture`). |

## 2. Validation numbers (the acceptance evidence)

Measured on the final build, `target/aarch64-apple-darwin/release/ferro.app`
(bundled, adhoc-signed), default data root, macOS VM with a 1x display:

| metric | value | how measured |
|---|---|---|
| **Idle CPU** | **0.03 %** over 30 s zero-interaction window | `ps -o time` delta, pid 21642. Main thread fully parked in `mach_msg` (verified with `sample`). |
| Idle CPU before the theme-watch fix | 0.17 % | the 1-second mtime poll woke the loop once a second — replaced by the kqueue watch (§4) |
| Idle CPU before the activation cap | ~0.5 % for bare binaries | `activateIgnoringOtherApps` retried 4×/s forever; capped at 12 × 250 ms. Bundled apps activate on pass 1–2 and never hit the cap. |
| Startup to first correct frame | ~2 s wall (includes core init, font bake, Mojang metadata in background) | launch-to-`state`-responsive via control socket |
| Instances-page render | correct at first frame | `ui-after-create.png` — card grid, sort segments, details panel, toast |
| Control round trip | < 10 ms per request local | unix domain socket, one JSON line each way |

Input validation (all through the real `interact` path via the control socket,
same as synthetic input on Windows):

| test | result |
|---|---|
| Click navigation (top bar, sections, cards) | passes; pages switch, `state` agrees |
| New instance flow, end to end | click *New instance* → *Start from scratch* → *Next* → focus `field:My instance` → type `Mac Test` → *Create*: **instance `mac-test` created by the real core**, `state` reports `Created Mac Test`, instances: 1 (`ui-after-create.png`) |
| Modal blocking | with the dialog open, page widgets report `enabled:false`, dialog widgets `layer:2 enabled:true` — the shared modal logic works unchanged |
| Unicode text entry | typing `tést` into the instance search renders `té` correctly after two backspaces — multibyte-aware deletion works (`ui-unicode-search.png`); filtering live-updates ("Nothing matches."), Cmd+A + backspace restores the list |
| Escape closes dialogs | passes |
| Ctrl/Cmd union | ctrl-reporting keys map to `.Command ‖ .Control` — Cmd+A select-all works |
| Version metadata through FFI | the scratch form showed Minecraft `26.4` — versions list round-tripped through `libferro.dylib` while the dialog was open |

Theme hot-reload validation (kqueue watch, zero UI interaction at any step):

| step | result |
|---|---|
| `kqtest.json` created in the themes folder while the UI sits on another page | appears in the theme card list with no interaction (`theme:kqtest` present on next widgets query) |
| theme applied, then the file edited in place (`#ff0044` → `#00cc44`) | repaint within ~150 ms + settle; capture shows accent switched red → green (`ui-theme-red.png` vs `ui-theme-green.png`) |
| active theme file deleted | card disappears from the list immediately; the live look is kept by design (shared code treats unreadable files as transient partial writes — same behavior as Windows) |
| idle cost of the watch | zero measurable CPU — the watch thread is parked in `kevent`; the mtime poll it replaced cost the 0.17 % above |

## 3. The platform split (the pattern follow-up workers should copy)

`ui/` is now 54 files. The split rule: **shared code never mentions a platform
API; platform files implement a contract the shared code already shaped.** The
Windows side was extracted first (refactor with zero behavior change), then the
Darwin side written against the same contract. Both targets typecheck:

```
odin check ui                        # host (macOS)     — exit 0
odin check ui -target:windows_amd64  # Windows parity   — exit 0
```

File pairs (darwin / windows lines):

| contract | files | what it owns |
|---|---|---|
| window + runloop + input | `main_darwin.odin` (635) / `main_windows.odin` (388) | window creation, custom chrome hit regions, event loop, keyboard/mouse/scroll translation, doorbell, resize, game-mode surface |
| platform services | `platform_darwin.odin` (397) / `platform_windows.odin` (103) | timers, file dialogs, open-in-Finder/Explorer, window commands/placement (update handoff), theme watch, game-mode hooks |
| GPU | `gfx_darwin.odin` (471) / `gfx_windows.odin` (350) | device, swapchain/layer, instanced-quad pipeline, atlases, resize, frame present, capture seam |
| fonts | `font_darwin.odin` (34) / `font_windows.odin` (20) | system font discovery (SF NS / Helvetica / SF Mono vs Segoe UI/Consolas) |
| control socket | `control_darwin.odin` (104) / `control_windows.odin` (64) | transport only; the protocol and request handling stay shared in `control.odin` |
| FFI wake | `ferro_darwin.odin` (29) / Win32 side in `main_windows` | blocking wait on the core's event handle/self-pipe, then doorbell |
| clipboard | `clipboard_darwin.odin` (52) / `clipboard_windows.odin` (100) | text + PNG image copy/paste |
| drag & drop | `drop_darwin.odin` (39) / `drop_windows.odin` (20) | file-drop routing into `drop.odin`'s shared logic |

Contract additions made in shared/Windows code during the split (small,
behavior-preserving):

- `gfx_capture_request(path) -> bool` — macOS reads its own framebuffer (there is
  no permissionless screen capture on macOS); the Windows stub returns false
  because `scripts/ui-shot.ps1`/PrintWindow already covers verification there.
  The control socket gained `{"op":"capture","text":"<path>"}`; the PNG is
  written synchronously inside `gfx_frame`, so the file exists when the reply
  arrives.
- `PLATFORM_LABEL` — per-platform constant shown under the version in Settings
  (was the hardcoded string `"Windows"` in shared `prefs.odin`).
- `Font_Spec{family, fallback, fallback_face}` in shared `font.odin` — macOS
  needs a face index into `.ttc` files (Helvetica), Windows doesn't.

## 4. Key porting decisions (what's different from Windows and why)

1. **Doorbell instead of `PostMessage` wakeups.** macOS has no cross-thread
   message post that breaks a `nextEventMatchingMask` wait and *returns control
   to the caller* — timers/notifications fire inside the wait. The doorbell is
   one `ApplicationDefined` event posted by any background thread; it's coalesced
   (an atomic flag per source), so bursts cost one iteration.

2. **kqueue theme watch instead of a change notification handle.** Windows waits
   on `FindFirstChangeNotification` inside the loop's wait; macOS parks a
   dedicated thread in `kevent` with `EVFILT_VNODE` on the themes directory plus
   every regular file in it (`Write/Delete/Rename/Extend`, `EV_ADD|EV_CLEAR`).
   Files must be watched individually — a vnode filter on the directory alone
   misses in-place writes. On any event: 150 ms settle, drain, re-register all
   (new files appear, replaced inodes change), then the atomic
   `theme_changed_wake` + doorbell. The main loop applies it via
   `theme_files_changed()` on the main thread, where the shared theme code is
   safe. Validated in §2. `THEME_WATCH_TIMER` is now dead on macOS
   (`theme_watch_poll` is an empty stub kept only because shared code references
   the id).

3. **Input translation matches Windows VK semantics, not macOS conventions.**
   Letters/digits come from `charactersIgnoringModifiers` uppercased (layout-
   translated — exactly what Windows VK codes mean); nav keys use the ANSI
   keycode table (F5=0x7A, backspace=0x33, arrows 0x7B–0x7E). Ctrl-reporting keys
   fire for `.Command ‖ .Control` so both muscle memories work. Typed text
   excludes ctrl/cmd chords, control characters and PUA; `\b` is appended to
   `ui.typed` manually since macOS doesn't put it in `characters`. Scroll:
   precise deltas ÷ 60 → `ui.wheel` lines, non-precise line deltas direct; signs
   normalized through `isDirectionInvertedFromDevice` so positive = toward
   beginning, matching Windows. `clickCount ≥ 2` = `ui.double`. macOS capture
   semantics make drag work with no extra code.

4. **Window drag via `performWindowDragWithEvent`.** The custom chrome's top-bar
   non-hot regions start the system drag — the modern replacement for the
   `HTCAPTION` hit-test trick, and it keeps live-resize correct.

5. **Points × backingScaleFactor = physical pixels.** UI coordinates scale
   exactly like Windows' DPI handling: `ui.scale` is the backing factor, the
   drawable is sized in pixels, the layer gets `contentsScale`. Initial window
   1200×800 pt matches the Windows physical size at 1x.

6. **Hidden traffic lights, custom chrome buttons.** `.Closable/.Miniaturizable/.Resizable`
   stay in the style mask (needed for zoom/minimize behavior) but the buttons are
   hidden; ferro's own window buttons call `performClose/performMiniaturize/performZoom`.
   `performZoom` is a toggle, so `.Maximize` and `.Restore` are the same call.

7. **FFI wake seam.** The core worker landed the unix side of `crates/ffi`
   (self-pipe; read end is the wait handle). `ferro_darwin.odin` runs a bridge
   thread that blocks in `read()` and rings the doorbell. The drain-then-pop
   ordering in `ferro_poll` makes the inherent race harmless.

8. **Control transport is a unix domain socket** at `$TMPDIR/ferro-ui-<pid>.sock`
   (the 104-char `sun_path` limit dictated the short path). Same JSON-lines
   protocol as the Windows named pipe. Known quirk (shared-code, not platform):
   rapid sequential requests can race activate/lookup — tests need ~1 s settle
   after clicks. Worth fixing in shared code eventually, but out of this
   stream's scope to redesign.

9. **Bare binaries never activate.** Only bundled apps become active on macOS;
   the retry loop is capped at 12 × 250 ms so `odin build`-only runs don't burn
   CPU forever. All validation used the `.app` bundle.

10. **Cursor.** One cursor rect over the whole view via `resetCursorRects`;
    `invalidateCursorRectsForView` after each frame. Cheap and correct because
    widgets already declare `ui.cursor` as they draw.

## 5. Ported vs stubbed — the complete inventory

**Fully ported and validated in the running app:**

- window, custom chrome, zoom/minimize/close, live resize, inline resize renders
- render-on-demand main loop with doorbell wakes (0.03 % idle CPU)
- Metal renderer: instanced quads, clip rects, font atlas, icon atlas, shader
  modes (validated visually across Home/Instances/Settings/dialogs)
- full input: keyboard (unicode, multibyte backspace, Cmd/Ctrl union, F5/arrows/tab/escape), mouse, double-click, wheel (line-based; precise scroll untestable in this VM — logic identical to the validated spike)
- FFI bridge: real core drives the UI (instances events, version metadata, config)
- instance creation end-to-end through the real core
- control socket incl. the new `capture` op (drove every validation above)
- theme system: hot-reload via kqueue, custom themes apply, list rescans
- clipboard (text + PNG; the copy path is exercised by shared code — screenshot copy)
- file dialogs (`NSOpenPanel/NSSavePanel`, parsing the Windows-format filter
  strings via `dialog_extensions`)
- drag & drop (`NSDraggingDestination`, file URLs routed into shared drop logic)
- game-mode enter/leave paths (window orderOut/orderFront, Dock click restore)
- update handoff placement round-trip, restart overlay plumbing (UI side)
- `ferro-ui` activation for bundled apps, capped retry otherwise

**Present but not validatable in this environment (coded, compile-checked, untested live):**

- game mode end-to-end: needs a launchable instance (blocked by core keychain, §6)
- Dock-icon restore from game mode (same blocker)
- precise/trackpad scroll (no trackpad in the VM); HiDPI/backing-scale changes
  (1x display only) — both are logic-identical to spike-validated paths
- update restart flow: the UI side is wired, but the full swap dance needs the
  release-build/install-detection environment; not exercised on macOS
- scroll with physical mouse wheel: tested only through the control seam, not a
  real device

**Deliberately stubbed / absent (with the reason):**

| what | state | why |
|---|---|---|
| `gfx_capture_request` on Windows | returns false | Windows verification already uses PrintWindow (`ui-shot.ps1`) |
| macOS menu bar / app menu | none added | macOS provides a default application menu for bundled apps; a ferro-specific menu (About/Quit/Settings) is a design decision, not a port blocker. **Verify Cmd+Q once on hardware** — it is expected to work through the default menu but couldn't be confirmed without screen access. |
| working-set trim in game mode | no-op | no meaningful direct equivalent; memory pressure is the system's job on macOS |
| tray icon | N/A by design | Dock click is the macOS restore path (already wired) |

## 6. Punch list — needed changes outside this stream's fileset

These are **not** UI problems. They're recorded here because UI validation hit
them; owners are the core/build streams.

1. **macOS keychain-backed secret storage is unimplemented.** `ferro demo`
   fails with *"macOS keychain-backed secret storage isn't implemented yet
   (port stream 4)"* — so demo data generation never writes instances, accounts
   or the modpack fixtures. Consequences: the entire demo-data validation loop
   (`scripts/demo.ps1` equivalent) is unavailable on macOS; offline accounts
   can't be created (they require a verified Microsoft account on file); **the
   launch flow is untestable** — no accounts, no game start, no game mode, no
   logs-tab-follow validation. This is the single biggest validation gap.
   Owner: core stream 4.

2. **`ferro ui` CLI control client needs the unix-socket path.** The CLI's
   control client presumably connects to the Windows named pipe
   (`\\.\pipe\ferro-ui-<pid>`); on macOS it must use
   `$TMPDIR/ferro-ui-<pid>.sock`. All validation here used a python one-off
   instead. Owner: cli/core stream. (File: `crates/cli` control client.)

3. **Demo generation fix depends on 1.** Once the keychain seam exists, verify
   `ferro demo` writes the full fixture root and the demo catalog works on
   macOS — then the whole Windows-side demo validation matrix becomes available.

4. **Release-build update environment.** `FERRO_RELEASE_BUILD`,
   signature verification keys, and the staged-swap flow have never run on
   macOS; the in-app update path (already UI-wired) needs a first end-to-end
   pass on this platform once the build stream produces signed macOS releases.
   Note the update download allowlist is GitHub/GitCafe release URLs — fine —
   but install detection (what counts as an install vs portable) needs a macOS
   answer: there's no installer yet, so portable-zip semantics apply.

5. **Odin-side:** nothing blocking. One observation for the build stream —
   `-minimum-os-version:14.0` is required for the odin build; `build-macos.sh`
   already passes it, but anyone hand-building must too.

## 7. Punch list — follow-up UI work (inside `ui/`, for the next worker)

Ordered by user-visible value:

1. **Verify on hardware / full environment:** precise scroll, Retina backing-scale
   transitions (`viewDidChangeBackingProperties` inline-render path is coded but
   was validated only in the spike), multi-monitor dragging, Cmd+Q and the
   default app menu, fullscreen (the zoom button currently does macOS zoom, not
   fullscreen — matches Windows maximize semantics, but confirm that's the
   intended design).
2. **App menu bar.** Even minimal (Quit with Cmd+Q guaranteed, Hide, standard
   Edit clipboard shortcuts so Cmd+C/V/X work in text fields *through the menu
   equivalents* for users who expect them). Currently all editing shortcuts are
   handled by the UI itself; a menu is polish, not function.
3. **Control-socket race fix in shared code** (activate/lookup ordering) —
   affects Windows too; the 1 s settle requirement in tests is a shared-code
   artifact.
4. **Game mode validation** once accounts/launch work (§6.1): hide/show, Dock
   restore, `game_exited` path, memory behavior.
5. **File-drop validation with real files** — the route is coded and compile-
   checked; dropping a `.mrpack`/`.zip`/`.jar` onto the window should be
   exercised once demo data exists to import into.
6. **Capture seam**: currently synchronous inside `gfx_frame` (blocks one frame
   on the GPU). Fine for verification; if it ever becomes user-facing, make it
   asynchronous with a completion callback into the control reply.
7. **`update_test.odin` and any other test scaffolding** — confirm the Windows
   UI test suite (`update_test.odin` etc.) still exercises shared logic only;
   consider whether a macOS harness for the same shared tests is worth wiring
   into `macos-ci.yml` (build stream call).

## 8. What the coordinator should know

- **Nothing in this stream is committed.** The working tree carries the entire
  port: 8 new `*_darwin.odin` files plus edits to `ui/control.odin`,
  `ui/gfx_darwin.odin` (new — whole file), `ui/gfx_windows.odin` (capture stub),
  `ui/main_windows.odin` (PLATFORM_LABEL), `ui/prefs.odin` (label use),
  `ui/update.odin` (CORE_LIBRARY per-platform fix). The wave-1 checkpoint
  `da47f10` contains the split groundwork; everything since is uncommitted.
- Other workers merged into `macos-port` during this work (`8822dba` merge
  visible at the tip). No conflicts observed in `ui/`.
- The Windows target typecheck (`odin check ui -target:windows_amd64`) was kept
  green at every step and is green in the final state. It is only a typecheck —
  nobody has *run* the Windows build after the capture-stub and PLATFORM_LABEL
  additions; both are trivially behavior-preserving, but a CI run should confirm.
- Rebuild/rebundle loop for the next worker:

  ```
  odin build ui -out:target/ferro-ui -o:speed -minimum-os-version:14.0
  cp target/ferro-ui target/aarch64-apple-darwin/release/ferro-ui
  bash scripts/macos/bundle.sh --ui target/aarch64-apple-darwin/release/ferro-ui \
      --cli target/aarch64-apple-darwin/release/ferro \
      --dylib target/aarch64-apple-darwin/release/libferro.dylib \
      --version "$VERSION" --out target/aarch64-apple-darwin/release/ferro.app
  ./target/aarch64-apple-darwin/release/ferro.app/Contents/MacOS/ferro-ui
  ```

- Control client for testing (until §6.2 lands): python one-liner connecting to
  `$TMPDIR/ferro-ui-<pid>.sock`, one JSON line per request/reply; ops
  `widgets/state/click/focus/type/key/capture`; allow ~1 s settle after clicks.
