# spike/macos/win — macOS windowing/input/runloop spike (throwaway)

Reference implementations for porting ferro's Windows windowing+runloop half to macOS.
**This is spike code: read it, copy the idioms, don't ship it.** The full findings report is
`spike/reports/phase0-windowing.md` — read that first.

Environment these were validated on: macOS 26.6.2 arm64 (Apple Virtual Machine, 1x display),
Odin dev-2026-12 (brew). Everything is unsigned/adhoc, no `.app` bundle needed except where noted.

## Layout

| demo | proves | run |
|---|---|---|
| `demo1_window` | minimal NSWindow bootstrap, manual event loop, correct pool discipline | `odin build . -out:demo1 && ./demo1` |
| `demo2_input` | NSView subclass input handlers (mouse/scroll/key/modifiers), flipped coords, tracking areas, synthetic NSEvent posting, retina probes | `odin build . -out:demo2 && ./demo2 [selftest]` |
| `demo3_chrome` | custom chrome: hidden titlebar + own traffic lights, drag region, key-window subclass requirement, self-capture to PNG, close-to-quit | see below |
| `demo4_wake` | background-thread → runloop wake mechanism (ApplicationDefined doorbell), latency + exactly-one-frame-per-wake measurement | `odin build . -out:demo4 && ./demo4 [postevent\|dispatch]` |
| `demo5_render` | **the capstone**: render-on-demand frame pump integrated with the doorbell; coalescing; occlusion/miniaturize behavior | `odin build . -out:demo5 && ./demo5` |

## demo3 in detail

```
odin build . -out:demo3
./demo3 x selftest            # FullSizeContentView (ferro-style), automated click phases
./demo3 plain x selftest      # same but plain style mask (comparison)
./demo3 x selftest capture    # writes /tmp/demo3_window.png (self-capture, no permissions)
./demo3 x resizeprobe         # programmatic resize: drawRect-per-step probe
./demo3 x modaltest           # doorbell-vs-window-drag responsiveness probe
./demo3 nativebuttons         # keep system traffic lights (visual comparison)
```

Or as a bundle (activation is faster and more reliable through LaunchServices):

```
mkdir -p demo3.app/Contents/MacOS
cp demo3 demo3.app/Contents/MacOS/
cp ../Info.plist demo3.app/Contents/   # shared minimal sample, also used for -sectcreate embedding
open demo3.app --args x selftest
```

The log is tee'd to `/tmp/demo3_log.txt` as well as stdout (needed because `open` detaches stdout).

## What to copy into the real port

- The **manual runloop shape** (demo1/demo5): per-iteration autorelease pool,
  `nextEventMatchingMask(Any, distantFuture, DefaultRunLoopMode, true)`, ApplicationDefined
  consumed locally, everything else `sendEvent`, then `updateWindows`.
- The **doorbell** (demo4/demo5): `otherEventWithType(.ApplicationDefined …)` + `postEvent(_, false)`,
  coalesced with an atomic wake-pending flag.
- The **frame pump** (demo5): drain core queue → `view->setNeedsDisplay(true)` → `updateWindows()`.
  Skip drawing when `(u64(window->occlusionState()) & 2) == 0` — AppKit does not.
- The **window class** (demo3): NSWindow subclass with `canBecomeKeyWindow`/`canBecomeMainWindow`
  returning true, `FullSizeContentView` + transparent hidden titlebar, system buttons hidden,
  drag via `performWindowDragWithEvent`.
- The **input handlers** (demo2): `isFlipped`, `acceptsFirstResponder`, `updateTrackingAreas`,
  `acceptsMouseMovedEvents`, the scroll delta rules.
- The **synthetic event posting** (demo2/demo3): `NSEvent.mouseEventWithType` /
  `keyEventWithType` + `postEvent` — the macOS replacement for ferro's `ferro ui click/type`
  automation. Scroll and modifier events cannot be synthesized this way.
