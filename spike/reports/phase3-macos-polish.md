# Phase 3 — macOS platform polish: menu bar, quit semantics, control-socket correctness

> **Archive note (added when upstreaming):** the multi-megabyte framebuffer captures this report names (`ui-*.png`, `cap-*.png`, `phase3-evidence/`) were validation ephemera and are stripped from the repository copy; the measurements and verdicts in the tables are the durable record. The small zoom/pixel-faithfulness images survive alongside this file.


Scope: punch-list items 2 and 3 of `phase1-ui-integration.md` §7 (app menu bar; the
control-socket "race"), plus the quit-path correctness they expose. Everything was
validated live against the offline demo root with the control socket and the
framebuffer capture seam. All work is in `ui/` — no `crates/` edits, although one
core-side behaviour was diagnosed (and documented) rather than changed. Windows
parity is preserved: `odin check ui -target:windows_amd64` passes, and the shared
edits are small and additive.

## Verdict matrix

| Item | Verdict |
| --- | --- |
| Menu bar (App/Edit/Window) | Implemented and validated end-to-end |
| Cmd+Q / Cmd+, / Cmd+V / Cmd+M / Cmd+H through real menu key equivalents | Validated live (repeatable; one VM caveat, §6) |
| Cmd+Q / close-request correctness | Fixed two real defects; quit is immediate, socket unlinks in ~0.1 s, game survives |
| Control-socket "activate/lookup race" | **Does not exist** — misdiagnosed; documented. Two adjacent real defects found and fixed instead |
| Idle CPU | 0.0 % across samples |
| `odin check ui` / `odin check ui -target:windows_amd64` | Both green |

## 1. The control-socket "race" does not exist

The punch list suspected an ordering race between a click's activation and the next
request's lookup, with a "1 s settle" requirement as its symptom. Analysis plus a few
hundred rapid-fire requests (zero settle anywhere) show there is no race:

* Requests are **strictly serialized**: `control_call` holds the pipe session until
  the reply, and `control_answer` resets the stage machine to `.Idle`. A lookup can
  never interleave between a click's activation and its answer.
* A click answers mid-frame the moment `interact` hands it to the widget, but any
  follow-up request is processed **after the frame that consumed the click**, because
  `control_receive` only runs at the top of a loop iteration and the click sets
  `app.dirty`/`ui.clicked`, guaranteeing a post-click frame is rendered first.
* What looked like a settle requirement is inherent **async-core latency**: installs,
  launches and version lists complete on core threads and arrive as events strictly
  later than any control reply. Tests must poll `state` for them. Sleeping a fixed
  time was never correct, just usually sufficient.

Validated empirically: 120 navigation ping-pong requests in 3.0 s with zero failures;
50 pipelined burst requests (5 requests written back-to-back on one connection, 10
rounds) with exact final state every time; the full new-instance dialog flow at
maximum speed. One test-side artifact surfaced and is worth knowing about: a scan
that picks a `field:` from a widget list captured **before** clicking "Next" can hit
the page behind the dialog — correctly reported as blocked (`enabled: false`). The
widget reply carries `enabled` precisely so tests can filter this.

Two **real** defects adjacent to the myth were found and fixed:

* **`.Activate` was single-frame strict.** If a click target wasn't drawn in the one
  frame after the lookup (scrolled or mid-layout), the request failed — but worse,
  the failure path was the *only* exit, so a widget that vanished for good would wait
  forever and wedge the strictly-serialized pipe. The stage now tolerates up to 3
  missed frames and fails honestly after the 4th.
* **Capture reported success when the PNG write failed.** The write happens inside
  `gfx_frame`, after which the control reply went out unconditionally. Capture is now
  a three-state status (`Pending`/`Done`/`Failed`, in `gfx_shared.odin`); the reply
  fails honestly for a bad output path and after 8 frames of drawable starvation
  (occluded window). Before the fix, `{"op":"capture","text":"/nonexistent/x.png"}`
  returned `{"ok":true}`; now it returns
  `{"ok":false,"error":"could not write the capture to \"/nonexistent/x.png\""}`.

## 2. The doorbell wedge (runloop correctness)

The doorbell latch (`wake_pending`) was cleared only when a doorbell *event* was
dequeued by the runloop's own drain. A doorbell consumed by a **nested** event loop
(window drag, modal panel, menu tracking) never reaches that drain — the latch stayed
set forever, suppressing every later ring, so control requests stalled until real
input happened along.

The tempting fix — clearing the latch before the drain — inverts the race: a ring
landing mid-drain posts an event the drain consumes, leaving the latch set with no
doorbell queued, a lost wakeup. The correct placement is **after the drain**: either
a doorbell is still queued (it wakes the blocking wait) or the latch is clear and the
next ring posts one. Losing the doorbell event itself is harmless because every wake
source also latches its own atomic flag (`control_wake`, `theme_changed_wake`), which
the loop checks regardless of how the iteration was entered.

## 3. Quit correctness — two real defects fixed

### 3a. The 6(+) second quit delay

When Cmd+Q (or any quit path) fired, `request_quit` ran inside the drain's `sendEvent`
dispatch — mid-iteration. The iteration then continued into the **blocking wait** with
every doorbell already consumed by the drain. With no repeating timer armed, that wait
sleeps until an unrelated event; measured cost in the demo (game running): **6 seconds**
before the loop even noticed `should_quit`. Fix: when `should_quit` is set, the loop
skips the blocking wait and re-evaluates at the loop top. Measured now: socket
unlinked **0.11–0.12 s** after Cmd+Q, window gone immediately.

### 3b. `terminate:` stranded the control socket

The old minimal menu wired Quit directly to `terminate:`, which exits the process
synchronously after `applicationWillTerminate:` — the manual runloop is abandoned
mid-event, so the epilogue's `control_stop()` never ran and the socket file was left
behind in `$TMPDIR`. All quit paths now converge on `request_quit()` (sets
`should_quit`, rings the doorbell) so the loop exits cleanly through its epilogue:

* menu **Quit ferro** (Cmd+Q) → `ferroQuit:` → `request_quit()`;
* the in-app close button / system close → `windowWillClose` → `request_quit()`;
* external quits (Dock menu, AppleScript) → `applicationShouldTerminate` →
  `request_quit()` + `.Cancel` (never `terminate:`'s mid-loop exit);
* `applicationWillTerminate` still runs `core_close`+`control_stop` as belt-and-braces
  for any hard termination that ignores the cancel.

There is deliberately **no quit confirmation anywhere, game running or not** —
matching Windows, where WM_CLOSE quits the launcher and the game (its own process)
keeps running; the Settings page's "When the game starts" copy says as much.
Validated: with the demo game running, Cmd+Q removes the window and socket in ~0.1 s
and the `sleep 45` game child survives reparented to launchd. The process itself
lingers up to 10 s in teardown — see §5.

## 4. The menu bar

`ui/menu_darwin.odin` (new) builds a real menu bar; `ui/menu_windows.odin` carries the
stubs the shared control ops reference on Windows.

**Application menu:** About ferro (`orderFrontStandardAboutPanel` — validated: a
284×170 panel appears in the window list), Settings… **Cmd+,**, Hide ferro **Cmd+H**,
Hide Others **Cmd+Opt+H**, Show All, Quit ferro **Cmd+Q**.

**Edit menu: Paste only (Cmd+V).** This is a deliberate design decision, not
incompleteness: ferro's text fields are append-only with no selection or undo model,
so Cut/Copy/Select All/Undo could only ever sit disabled — a menu full of dead items
is worse than a small honest one. Paste has a real meaning (append clipboard text),
and it is implemented once, in the shared `text_field` (`ui/ui.odin`): Ctrl+V reads
the clipboard and feeds printable runes through the same `ui.typed` path as typed
input, so it works on Windows too. Line breaks are dropped (single-line fields).

**Window menu:** Minimize **Cmd+M** and Zoom targeting `darwin_window()` explicitly
(immune to focus quirks while a dialog is open). No Close item: closing ferro's only
window quits the launcher, so a Cmd+W "close" would be a second, weaker Cmd+Q —
single-window apps that terminate with their window omit it. No View menu: F5 already
reaches the view un-intercepted and is page-scoped.

**Key equivalents are the point of the menu.** macOS checks menu key equivalents
before the key window's view ever sees the event, so any chord the menu claims must
be performed *by the menu item*. Settings… and Paste inject exactly the ferro key
event a real Ctrl+4/Ctrl+V reaching the view would have produced — menu and keyboard
can never diverge. Hide/minimize/zoom are the native methods.

Validation evidence (live, CGWindowList-verified unless noted):

* Cmd+, → Settings page (`oskey` seam; screenshot `phase3-evidence/settings-via-cmd-comma.png`);
* Cmd+V → clipboard text lands in the focused field ("survival" pasted into the
  Instances search filters the grid to just Survival Plus — screenshot
  `phase3-evidence/paste-filtered-instances.png`; 7 backspaces restore it);
* Cmd+M → window reports `onscreen=false` (miniaturized);
* Cmd+H / menu hide → `onscreen=false`; menu unhide_all → `onscreen=true` again;
* menu zoom → bounds 1200×800 @ (100,300) ↔ 1600×1095 @ (0,30) and back;
* menu about → the About panel window appears;
* unknown menu action / unknown oskey key → honest error replies.

### Test seams: `menu` and `oskey` control ops

`menu` runs a named menu action through the same procs the items target, so testing
the seam tests the real wiring. `oskey` synthesizes a real `NSEvent` keyDown+keyUp
pair and posts it into the app's own event queue, travelling the exact dispatch path
of a hardware keystroke — including the menu key-equivalent interception that decides
whether the view ever sees it. This matters because CGEvent injection does **not**
reach the app in this VM at all (verified in the reproduction phase), and the control
pipe's ordinary `key` op injects below AppKit and can never exercise menu
equivalents. Both ops are answered before the game-mode check so they stay available
while the window is hidden — Cmd+Q is the prime example: a person can quit while the
game runs, so the control API must be able to as well.

## 5. The 10-second teardown with a game running (diagnosed; core-side, pre-existing)

With a game running, the process takes the full tokio `shutdown_timeout` of **10 s**
to exit after the loop finishes. The sample shows why: `Host::drop` waits for
`spawn_blocking` tasks, which cannot be aborted, and the game-exit watcher is parked
in `wait4` for a child that deliberately outlives the launcher (the Windows close
semantics). This is **shared cross-platform behaviour** — Windows has the identical
shutdown path; it just also has no persistent socket file to strand. It is documented
here rather than fixed: changing core shutdown semantics is outside this stream, and
the alternatives all trade correctness (unclean runtime teardown) for invisibility
(the window is already gone). The user-visible parts are unaffected:

* window and menu bar disappear immediately;
* the control socket now unlinks **before** `core_close` (epilogue reordered), so no
  client can connect to a dead endpoint during those 10 s — the socket is the UI's
  endpoint and dies with the loop;
* the game survives, as designed.

If a future stream wants the process gone promptly too, the honest fix is in
`crates/core/src/api.rs` (`shutdown_background`, or detaching the game watcher from
the runtime), weighed against interrupting in-flight install/pack-update writes.

## 6. Validation environment caveats

* **The app is never frontmost in this VM** (`UserNotificationCenter` holds focus and
  `NSRunningApplication.activate` is a no-op returning success). Menu key equivalents
  nevertheless fire — they're matched in `sendEvent` before window dispatch — but
  early testing produced confusing intermittency, one instance of which was amplified
  by test-harness process reaping: a launcher killed as part of its test shell's
  process group looks like "Cmd+Q didn't work". Final methodology: launcher spawned
  with `start_new_session` (reparented to launchd), timing measured with zombie-aware
  process-state polling. Under that methodology: 6/6 fresh-launch Cmd+Q trials quit in
  ~0.24 s, and Cmd+, navigation repeated 3/3.
* A mid-session temp-directory wipe destroyed the first harness (not the repo); all
  evidence was regenerated and is in `phase3-evidence/` or cited from measured output.
* Idle CPU is 0.0 % across repeated 1 s `top` samples (spec: ~0.03 % ceiling) with the
  window idle on Home.

## 7. Files changed

* `ui/menu_darwin.odin` (new) — menu bar, menu action seams, oskey synthesis;
* `ui/menu_windows.odin` (new) — platform stubs;
* `ui/main_darwin.odin` — delegate terminate handlers, menu install point, close
  semantics, doorbell latch fix, quit wait skip, epilogue order;
* `ui/control.odin` — protocol docs (ordering myth), `menu`/`oskey` ops, Activate
  patience, capture status;
* `ui/gfx_shared.odin` — `Capture_Status`;
* `ui/gfx_darwin.odin` — capture write outcome plumbing; `ui/gfx_windows.odin` — stub;
* `ui/ui.odin` — Ctrl+V paste in the shared text field (both platforms).

Validation harness (not committed): python control client + CGWindowList inspector
under the temp harness dir; race/feature scripts cited above.
