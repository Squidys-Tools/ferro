# Phase 0 spike report: macOS windowing, input and runloop for ferro

**Status: complete.** All six assigned areas validated with running Odin code in
`spike/macos/win/` (demo1…demo5), on macOS 26.6.2 arm64 (Apple Virtual Machine), Odin
dev-2026-12 (brew). Nothing here touches the Metal/rendering half (parallel workstream);
where windowing meets rendering (Retina drawable sizes, occlusion skipping), the seam is
documented.

Recommended reading order: this report, then `spike/macos/win/README.md`, then demo5
(the capstone architecture), then demo3 (chrome) and demo2 (input).

---

## 0. Executive summary — the architecture the port should use

```
main thread (manual runloop):
  for !should_quit {
      pool := NS.AutoreleasePool.alloc()->init()
      event := app->nextEventMatchingMask(NS.EventMaskAny, NS.Date.distantFuture(), NS.DefaultRunLoopMode, true)
      if event != nil {
          if event->type() == .ApplicationDefined {
              sync.atomic_store(&wake_pending, 0)      // doorbell consumed; don't sendEvent it
          } else {
              app->sendEvent(event)                    // input, resize, close — normal AppKit dispatch
          }
      }
      for ev in core_poll() { apply(ev); }             // drain ferro-core events
      if state_changed { view->setNeedsDisplay(true) } // dirty tracking, ferro already has this
      app->updateWindows()                             // flushes deferred draws: drawRect runs HERE
      pool->drain()
  }

background thread (ferro-core inside the dylib):
  push event into queue
  if sync.atomic_exchange(&wake_pending, 1) == 0 {     // coalesced doorbell
      postEvent(otherEventWithType(.ApplicationDefined, …), false)   // documented thread-safe
  }
```

Validated numbers for this exact shape: **wake latency 0.13–0.57 ms** (target was <5 ms),
**exactly one frame per meaningful wake**, **0.0 % CPU when idle**, bursts coalesce to a
single wake and a single frame, and the loop **stays responsive while the user drags the
window by its titlebar** (unlike Windows modal loops).

---

## 1. Toolchain bootstrap and Objective-C interop idioms

### 1.1 Toolchain

- `brew install odin` → Odin dev-2026-12 at `/opt/homebrew/Cellar/odin/2026-12/libexec`.
  Apple Silicon homebrew prefix `/opt/homebrew` — no Rosetta needed; everything is native arm64.
- Odin ships **complete generated bindings** for AppKit, Foundation, CoreGraphics,
  CoreFoundation, Objective-C runtime:
  - `import NS "vendor:darwin/AppKit"` — `NS.Window`, `NS.View`, `NS.Event`, `NS.Application`,
    `NS.Color`, `NS.BezierPath`, `NS.Timer`, `NS.AutoreleasePool`, `NS.String`, …
  - `import ObjC "core:sys/darwin/ObjectiveC"` — runtime API: `objc_allocateClassPair`,
    `class_addMethod`, `objc_registerClassPair`, `objc_lookUpClass`, `class_createInstance`.
  - `import CG "core:sys/darwin/CoreGraphics"`, `import CF "core:sys/darwin/CoreFoundation"`
    (CF includes the libdispatch procs, e.g. `CF.dispatch_async_f`).
- **Read `/opt/homebrew/Cellar/odin/<ver>/libexec/vendor/darwin/README.md` before writing any
  Cocoa code.** It documents method naming (`initWithContentRect` → `initWithContentRect`,
  `convertPoint:fromView:` → `convertPoint_fromView`, underscore joins), memory management
  rules, and bit_set option types. Also read `vendor/darwin/AppKit/AppKit_extras_delegates.odin`.
- Build: `odin build . -out:demo` — no extra link flags needed for AppKit; the vendor
  packages carry their own `foreign import` directives. No Xcode required (Command Line
  Tools' linker is enough; brew Odin brings its own LLVM).

### 1.2 The idioms, as validated

**Calling Objective-C from Odin.** Objects are typed pointers (`^NS.Window`) and methods are
called with `->`:

```odin
app := NS.Application.sharedApplication()
app->setActivationPolicy(.Regular)
window := NS.Window.alloc()->initWithContentRect(NS.Rect{{100,100},{640,480}}, {.Titled, .Closable, .Resizable, .Miniaturizable}, .Buffered, false)
window->setTitle(NS.AT("title"))          // NS.AT makes an autoreleased NSString from a literal
```

**Creating an Objective-C subclass at runtime** (the pattern used everywhere in the demos —
copy this; do not use `@(objc_implement)` for which no working examples exist in the wild):

```odin
demo_view_class :: proc() -> ObjC.Class {
    if cls := ObjC.objc_lookUpClass("FerroDemoView"); cls != nil {
        return cls                       // already registered (re-entrant safety)
    }
    cls := ObjC.objc_allocateClassPair(intrinsics.objc_find_class("NSView"), "FerroDemoView", 0)

    is_flipped :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool {
        return true
    }
    ObjC.class_addMethod(cls, intrinsics.objc_find_selector("isFlipped"), auto_cast is_flipped, "B@:")
    …
    ObjC.objc_registerClassPair(cls)
    return cls
}

obj := ObjC.class_createInstance(cls, 0)          // class_createInstance == [cls alloc]
view := (cast(^NS.View)obj)->initWithFrame(frame) // then call the initializer
```

**Method type encodings** (first two implicit params are `self` `@` and `_cmd` `:`):

| encoding | meaning |
|---|---|
| `v@:` | void, no arguments |
| `v@:@` | void, one object argument (NSEvent*, NSNotification*) |
| `B@:` | BOOL return, no arguments |
| `v@:{CGRect={CGPoint=dd}{CGSize=dd}}` | void, one CGRect by value — required for `drawRect:` |

**`proc "c"` callback pitfalls — all hit and fixed in this spike:**

1. `proc "c"` procs have **no implicit Odin context**. Any use of `fmt`, logging, allocation,
   or dynamic arrays inside them needs `context = runtime.default_context()` as the first
   statement — same pattern as ferro's Windows `wnd_proc`. Forgetting it corrupts state or
   crashes in non-obvious ways.
2. **Delegate template procs are different**: `NS.application_delegate_register_and_alloc`
   and `NS.window_delegate_register_and_alloc` templates take plain Odin procs (default
   calling convention, no `context` fixup needed) — the generated thunks do the bridging.
   They are registered per-class with a name and optional user context pointer:
   `NS.window_delegate_register_and_alloc({windowWillClose = proc(n: ^NS.Notification) {…}}, "MyDelegateClass", nil)`.
3. **Autorelease pools**: create one at startup, and **one per iteration of the manual
   runloop** (`pool->drain()` at the bottom). Events and AppKit internals autorelease objects;
   without the per-iteration drain the process leaks continuously. **Every background thread
   that touches Objective-C objects needs its own pool** (`NS.AutoreleasePool.alloc()->init()`
   at thread start). This matters for the doorbell thread.
4. **`NSTimer` with a block**: `intrinsics.objc_block(proc "c" (timer: ^NS.Timer) { context = runtime.default_context(); … })`
   wrapped in `NS.Timer.scheduledTimerWithTimeInterval_repeats_block(seconds, repeats, block)`.
   Validated: **timers fire fine inside the manual `nextEventMatchingMask` loop** — and
   importantly, a timer firing *inside* the blocking wait does not cost an outer loop iteration.
5. **Memory**: MRC rules apply. Objects from `alloc`/`init`/`copy` are owned (`release` when
   done); everything else is autoreleased. `CGEvent`/`CGImage` etc. are CF objects: release
   with `CF.Release(auto_cast cg)`. Odin-side allocations (`fmt.aprintf`) are Odin's problem:
   match allocation and deletion — `delete()` on a string literal aborts the heap (SIGABRT,
   exit 134). When the core/UI boundary copies strings, copy them explicitly.
6. **Odin compile quirks hit**: enum-typed foreign params want the enum value not a compound
   bit_set literal (`.IncludingWindow` not `{.IncludingWindow}`); iterating array literals
   needs a named variable (`buttons := [?]NS.WindowButton{…}` then `for b in buttons`);
   runtime string concatenation needs `strings.join` or `fmt.tprintf` (`+` is constants only);
   file writing is `os.create()` + `os.write(f, transmute([]u8)str)`;
   `@(private="file")` is invalid on foreign import blocks; delegate fields use Odin calling
   convention (above).
7. **libdispatch**: if ever needed, `_dispatch_main_q` must be declared manually:

```odin
foreign import dispatch_lib "system:System.framework"
@(default_calling_convention="c")
foreign dispatch_lib {
    @(link_name="_dispatch_main_q")
    _dispatch_main_q: CF.dispatch_queue_s
}
// CF.dispatch_async_f(&_dispatch_main_q, ctx, proc "c" (data: rawptr) {…})
```

   (Spoiler: you don't need it — see §4.)

### 1.3 The manual runloop bootstrap sequence

Validated correct order (demo3):

```odin
app := NS.Application.sharedApplication()
app->setActivationPolicy(.Regular)      // dock icon, normal app behavior — must precede windowing
// … create window, view, delegates …
app->finishLaunching()                  // see below — include it, harmless and correct
window->makeKeyAndOrderFront(nil)
app->activate()                         // modern API (macOS 14+)
app->activateIgnoringOtherApps(true)    // deprecated but still does the real work; call both
// … enter manual loop
```

`finishLaunching` normally belongs to `NSApplicationMain`. With a hand-rolled loop the
process never gets it unless called explicitly; omitting it correlates with activation
problems in testing. Keep it.

**Activation reality for bare binaries (no bundle):** the app does not become active
instantly — `appActive=false` for the first few hundred ms even with both activate calls.
A retry loop fixes it completely (demo3: active after ~370–630 ms from start):

```odin
// in a repeating timer or idle iteration until isActive():
if !app->isActive() {
    app->activate(); app->activateIgnoringOtherApps(true)
    window->makeKeyAndOrderFront(nil)
}
```

Launched through LaunchServices (`open demo3.app`), the same binary activates immediately
and never needs retries. Neither case blocks input delivery entirely — posted events still
arrive in non-active apps — but keyboard focus and click behavior are correct only when active.
For ferro this barely matters (the shipped product is a signed `.app`); for development the
retry loop is 6 lines.

---

## 2. Custom window chrome

**Everything ferro needs works, and is validated end-to-end with synthetic clicks.**

### 2.1 The recipe (demo3, exact)

```odin
style := NS.WindowStyleMask{.Titled, .Closable, .Miniaturizable, .Resizable, .FullSizeContentView}
// NSWindow SUBCLASS — see the key-window pitfall below
window := (cast(^NS.Window)ObjC.class_createInstance(ferro_window_class(), 0))->initWithContentRect(rect, style, .Buffered, false)
window->setTitlebarAppearsTransparent(true)
window->setTitleVisibility(.Hidden)
// hide the system traffic lights:
for b in [?]NS.WindowButton{.CloseButton, .MiniaturizeButton, .ZoomButton}… {
    btn := window->standardWindowButton(b)
    if btn != nil { btn->setHidden(true) }
}
```

Result (captured in-app, `/tmp/demo3_window.png`): content extends edge-to-edge under the
invisible titlebar, **native corner rounding and drop shadow are preserved**, native resize
edges/corners work, `minSize` is honored. The window reads exactly like ferro on Windows.

### 2.2 The critical pitfall: key window status

> **Hiding all three traffic lights makes a stock NSWindow refuse key/main status —
> and non-key windows never deliver mouse clicks to views normally.** The first click is
> eaten as activation, subsequent clicks don't reach the content view either.

Fix (validated): subclass NSWindow and override both:

```odin
can_become_key :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool { return true }
can_become_main :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool { return true }
ObjC.class_addMethod(cls, intrinsics.objc_find_selector("canBecomeKeyWindow"), auto_cast can_become_key, "B@:")
ObjC.class_addMethod(cls, intrinsics.objc_find_selector("canBecomeMainWindow"), auto_cast can_become_main, "B@:")
```

With the subclass: `key=true main=true`, all clicks deliver. Without it: nothing delivers.
This cost an hour of the spike; it's now free for the port.

### 2.3 Drag region, window buttons

- **Drag region** (= HTCAPTION on Windows): in `mouseDown`, if the point is in the top bar
  and not on a button, call `window->performWindowDragWithEvent(event)`. Validated working.
  **Important bonus discovery**: on modern macOS this is *asynchronous* — the window server
  drives the move and **the app's runloop keeps running during the drag** (validated: an
  ApplicationDefined doorbell posted mid-drag was consumed 0.3 ms later). No modal-loop
  starvation for window moves, unlike `WM_NCLBUTTONDOWN` drags on Windows.
- **Window buttons**: hit-test in the same `mouseDown`; actions are `performClose`,
  `performMiniaturize`, `performZoom` — all validated working, all honor the user's system
  settings and accessibility permissions correctly by construction.
- `performClose` fires the full close pipeline: `windowWillClose` delegate notification,
  `isVisible` → false. **Pitfall**: with a manual runloop, `applicationShouldTerminateAfterLastWindowClosed`
  **never fires** — that machinery lives in `[NSApplication run]`. Manage lifetime yourself
  (demo3 sets `should_quit` in `windowWillClose`; the loop condition checks it).

### 2.4 Coordinate spaces — write this on the wall

- `NSEvent.locationInWindow` is in **window coordinates, bottom-left origin**, spanning the
  **full frame height** including the invisible titlebar area of a FullSizeContentView window.
- `contentLayoutRect` is still ~28 pt shorter than the frame (macOS accounts for the hidden
  titlebar even when content overlaps it). ferro must do layout in **view coordinates**, never
  in contentLayoutRect terms.
- With `isFlipped=true` on the content view, `view->convertPoint_fromView(event->locationInWindow(), nil)`
  yields **top-left-origin coordinates identical to Windows client coordinates**. Validated:
  a synthetic click posted at window `(20, frameH−14)` arrived in the view as `(20.0, 14.0)`,
  hitting the close circle drawn at top-left y=14.
- Ergo: ferro's layout engine and hit-testing can keep its top-left-origin model untouched.

### 2.5 Self-capture for testing (no permissions needed)

```odin
img := CG.WindowListCreateImage(CG.RectNull, .IncludingWindow, CG.WindowID(window->windowNumber()), .BestResolution)
rep := NS.BitmapImageRep.alloc()->initWithCGImage(img)
data := rep->representationUsingType(.PNG, nil)
data->writeToFile_atomically(NS.String.alloc()->initWithOdinString(path), true)
```

Validated: captures our own window **including shadow** (+34 px margin per side at 1x: a
700×500 pt window captured as 768×568 px) without any screen-recording permission, because
apps may always read their own windows. This is the macOS replacement for ferro's
`scripts/ui-shot.ps1` verification loop: build, run, self-capture, read the PNG.
Rounded corners and shadow confirmed visually correct in the capture.

---

## 3. Input translation

All handlers validated in demo2/demo3 via synthetic events. The view needs:

```odin
isFlipped           -> true   // top-left origin
acceptsFirstResponder -> true // or keyDown never arrives
// plus window->setAcceptsMouseMovedEvents(true) or mouseMoved never arrives
// plus updateTrackingAreas override for mouseEntered/Exited/Moved tracking areas
```

### 3.1 Mouse

- `mouseDown/Up/Dragged`, `rightMouseDown/Up`, `mouseMoved/Entered/Exited` — all delivered
  with `event->locationInWindow()`; convert with `convertPoint_fromView(_, nil)`.
- `clickCount` distinguishes double clicks (validated: synthetic clickCount=2 arrives as 2).
- **Tracking areas**: re-create in `updateTrackingAreas` — they don't survive frame/superview
  changes. `.InVisibleRect` makes AppKit track the visible rect automatically. Options used:
  `{.MouseEnteredAndExited, .MouseMoved, .ActiveInKeyWindow, .InVisibleRect, .EnabledDuringMouseDrag}`.
- ferro's hover state, click-through behavior and double-click handling all map directly.

### 3.2 Scroll wheel — the one real platform difference

Read `scrollingDeltaX/Y` — it is already sign-normalized for the user's "natural scrolling"
preference (do not invert it yourself; `deltaX/Y` is the raw physical direction).

Units depend on `hasPreciseScrollingDeltas()`:

| `hasPreciseScrollingDeltas` | source | `scrollingDelta` units | conversion for ferro |
|---|---|---|---|
| `true` | trackpad / precise wheel | **points** (fractional, e.g. −7.5) | use directly; multiply by a scroll-speed factor as desired |
| `false` | classic mouse wheel | **lines** (usually small integers ±1..±3) | multiply by a line height (ferro already has this concept) |

`phase`/`momentumPhase` distinguish finger-on-trackpad scrolling from inertia — ferro can
ignore both initially (Windows has no equivalent and does fine). **This is unvalidatable on
the spike VM** (no trackpad hardware; see §7) — the formulas are from Apple's documentation,
not measurement.

### 3.3 Keyboard

- `keyDown/keyUp` carry `keyCode` (hardware scan code, layout-independent — matches Windows
  virtual-key usage), `characters` (layout+modifier-resolved text), `charactersIgnoringModifiers`,
  `isARepeat`, and `modifierFlags` bitset.
- **Modifier tracking**: ferro tracks Ctrl/Shift itself on Windows because synthetic input
  doesn't move `GetKeyState`. On macOS this is unnecessary — **every event carries the full
  modifier state in `modifierFlags`**, and `flagsChanged` events fire for pure modifier
  presses. Read `.Shift/.Control/.Option/.Command in event->modifierFlags()`.
- Validated: synthetic Cmd+C arrives with `.Command` set, plain keys arrive with chars resolved,
  backspace as `\x7f` keyCode 0x33.
- IME/dead-key composition not investigated (ferro uses raw input for everything); if ever
  needed, the `NSTextInputClient` protocol is the integration point — note as future work.

### 3.4 Synthetic events for programmatic control (ferro ui click/type equivalent)

Fully working replacement for ferro's Windows automation, **no accessibility permissions
needed for in-process posting**:

```odin
down := NS.Event.mouseEventWithType(.LeftMouseDown, CG.Point{x, y}, {}, 0, window->windowNumber(), nil, 0, 1, 1.0)
app->postEvent(down, false)   // false = at end of queue
// keyEventWithType(.KeyDown, loc, mods, 0, windowNumber, nil, chars, chars, false, keycode) for keys
```

- Mouse coordinates are window-relative bottom-left; `windowNumber` must be the target window's.
- Delivered events are **indistinguishable from real input** at the view level — same
  hit-testing, same responder chain, same modal dialogs blocking them. Validated end-to-end:
  content clicks, double clicks, drag-region clicks, close-button clicks, keys with modifiers.
- **Cannot synthesize**: scroll events (no way to give them a windowNumber — CGEvent-derived
  NSEvents come without one and `postEvent` drops them) and `flagsChanged`. `CGEventPostToPid`
  / `CGEventPost` into the HID stream are **silently blocked on this VM** (and increasingly
  restricted on real macOS) — don't design anything around them.
- For ferro's UI-test automation this is strictly better than the Windows pipe protocol: post
  from a test harness thread inside the process, or expose a control socket that posts events.

### 3.5 First-click activation nuance

Not reproducible once the key-window subclass is in place — clicks deliver even on first
activation. No `acceptsFirstMouse` work needed. (If weird click-eating ever appears with
multiple windows, `acceptsFirstMouse` in the view is the knob.)

---

## 4. The wake mechanism (ferro.dll's event handle → macOS)

**Decision: synthetic `ApplicationDefined` NSEvent via `postEvent`. Validated.**

| metric | requirement | measured |
|---|---|---|
| wake latency | < 5 ms | **0.13–0.57 ms** across runs |
| frames per wake | exactly 1 | **exactly 1** (demo4/demo5 logs) |
| idle CPU | ~0 % | **0.0 %** (`ps` during silent period) |

```odin
// background side — thread-safe per Apple docs; GLFW/Chromium/JUCE all do exactly this:
event := NS.Event.otherEventWithType(.ApplicationDefined, CG.Point{0,0}, {}, 0, windowNumber, nil, 0, 0, 0)
NS.Application.sharedApplication()->postEvent(event, false)

// main loop side:
if event->type() == .ApplicationDefined {
    // consume it here — do NOT pass to sendEvent (nothing handles it; harmless but pointless)
}
```

**Coalescing matters**: posting one event per core push means a 5-event burst wakes the loop
5 times (4 of them draining an empty queue — validated in demo5 phase 3). With an atomic
wake-pending flag (auto-reset-event semantics, exactly matching ferro.dll's Win32 event):

```odin
old := sync.atomic_exchange(&wake_pending, 1)
if old != 0 { return }  // a wake is already queued; the drain will see everything
…postEvent…
```

a burst of 5 becomes **one wake, one drain, one frame** — validated.

**Rejected alternative**: `dispatch_async_f` to the main queue. The block *does* execute on
the main thread (measured), but it does **not** wake a thread blocked inside
`nextEventMatchingMask` — the loop stays asleep until some other event arrives. It's the
wrong shape for ferro regardless: we want the runloop to resume, not a block to run
out-of-band. Documented in demo4.

Other alternatives considered and rejected without prototyping: a mach port or a pipe/FD
integrated as a runloop source (more moving parts than postEvent, no benefit), `CFRunLoopStop`
+ manual CFRunLoop driving (fighting the framework; AppKit wants `nextEventMatchingMask`).

**Window-drag responsiveness bonus** (§2.3): the loop is not blocked by window moves.
Live *resizes* are the remaining modal case — see open questions (§7).

---

## 5. Retina / backingScaleFactor / HiDPI

**Environment limitation: this VM has a virtualized 1× display (AppleParavirtDisplay,
1600×1200 @1x). Real 2× rendering and multi-display dragging could not be validated.**
Everything in this section is correct-by-construction from the architecture, but the
2× behavior must be re-verified on real hardware before release. This is the spike's one
incomplete validation.

What's established:

- `window->backingScaleFactor()` and `window->screen()->backingScaleFactor()` exist and
  report 1.0 here. `viewDidChangeBackingProperties` fires when the backing properties change
  (the handler is implemented and compiles; it only ever fires once at setup on a 1× machine).
- The port needs exactly two scale-aware seams:
  1. **Layout/input in points** — everything in §2–§3 is already in points, scale-independent.
     Ferro's logical pixels map 1:1 to points. Nothing to do.
  2. **Drawable pixel size** — for the Metal layer: `layer.contentsScale = window->backingScaleFactor()`
     initially and in `viewDidChangeBackingProperties`, and size the drawable as
     `convertRectToBacking(view->bounds())` (i.e. points × scale). This is the Metal
     workstream's integration point; windowing provides the hook.
- **Info.plist embedding without a bundle works**:

  ```
  odin build . -out:ferro-ui "-extra-linker-flags:-sectcreate __TEXT __info_plist Info.plist"
  ```

  Validated: the embedded plist is present in `__TEXT,__info_plist` and parses back as valid
  XML plist with `NSHighResolutionCapable=true`. Whether macOS honors it for backing-scale
  purposes on a real Retina machine is untestable here (1x display). The recommended shipping
  shape is a proper `.app` bundle anyway — LaunchServices activation is faster and more
  reliable, the dock icon/name come for free, and the plist lives in `Contents/Info.plist`.
  Treat the embedded plist as a dev-build convenience, not the shipping mechanism.
- **Minimum plist** for ferro (validated parse): `CFBundleIdentifier`, `CFBundleName`,
  `CFBundleExecutable`, `CFBundlePackageType=APPL`, `NSHighResolutionCapable=true`,
  `NSPrincipalClass=NSApplication`, `LSMinimumSystemVersion=14.0`. The full demo3 copy is in
  `spike/macos/win/demo3_chrome/demo3.app/Contents/Info.plist` (same file: `spike/macos/win/Info.plist`).
- Self-capture at `.BestResolution` captures at backing scale (768×568 for a 700×500 window
  at 1x + shadow margins) — on Retina the captures double, which also makes the capture a
  backing-scale test by itself on real hardware.

---

## 6. Render-on-demand integration

**Validated in demo5 — copy its main loop wholesale.** Numbers from the actual run:

| scenario | expected | measured |
|---|---|---|
| burst of 5 core events | 1 wake, 1 frame | **1 wake, 1 frame** ✓ |
| 3 events 300 ms apart | 3 wakes, 3 frames | **3 wakes, 3 frames** ✓ |
| burst with coalescing off | redundant empty wakes, still 1 frame | **5 wakes, 4 empty, 1 frame** ✓ |
| silence | no frames, 0% CPU | **0 frames, 0.0% CPU** ✓ |
| total loop iterations over 10.8 s scripted run | ≈ events+1 | **14 iterations, 9 drawRects, all accounted** ✓ |

The pump: state changes → `view->setNeedsDisplay(true)` → `app->updateWindows()` in the loop
→ AppKit calls `drawRect` exactly once per flush. `updateWindows` with nothing dirty is a
no-op. This replaces both ferro's dirty-flag `MsgWaitForMultipleObjects` frame logic and its
`InvalidateRect`/`WM_PAINT` flow.

**Experiment E1 — is `updateWindows` even necessary?** No, strictly: `setNeedsDisplay` called
from a timer inside the blocked runloop produced a `drawRect` 0.2 ms later with no explicit
flush — AppKit registers its own runloop observers that flush deferred display before the
loop sleeps. **Keep calling `updateWindows()` anyway**: it makes the flush point deterministic
(frames land inside the processing iteration rather than at sleep time, which simplifies
frame-time reasoning), costs nothing when clean, and matches GLFW's battle-tested loop shape.

**Experiment E2 — occlusion/miniaturize.** Validated, and important:

> **AppKit does NOT suppress `drawRect` for occluded or miniaturized windows.** A core event
> pushed while the window was fully miniaturized (`occlusionState` visible bit clear for 700+
> ms) produced a normal `drawRect`. The work is wasted — nobody can see it.

Ferro must therefore gate rendering itself: check `(u64(window->occlusionState()) & 2) != 0`
(or track `windowDidChangeOcclusionState` / `windowDidMiniaturize` delegate notifications)
and skip the render work when hidden while still consuming core events. This matters for
ferro's `on_launch=hide` mode: on Windows the hidden window draws nothing because there's no
invalidation; on macOS naivety would burn GPU/CPU into the void. Conversely this is good news
for correctness: no weird deadlocks, drawing never blocks on visibility.

**Bindings pitfall**: `NS.WindowOcclusionState` in Odin's generated bindings is an *enum* with
only `Visible = 2`, but macOS 26 returns bitmask values like `0x2002`/`0x2000` (bit 13 is an
undocumented "state valid" bit). Formatting it as an enum prints `%!(BAD ENUM VALUE=8194)`.
Treat it as a bitmask: cast to `u64` and test bit 1.

**Resize behavior**: programmatic resizing (40 steps in a tight loop) produces ~**one drawRect
per step, no batching** (39/40 measured). Real user-drag resizing couldn't be synthesized
(synthetic input can't grab the resize edge), but AppKit is documented to run live resize in
`NSEventTrackingRunLoopMode` — see open questions. For the Metal port: the swapchain-equivalent
resize must happen inside `drawRect`/layout based on current bounds, and because macOS resize
redraws every step there's no need for ferro's Windows `WM_SIZE` immediate-present trickery —
the platform already does the right thing.

**needsDisplay semantics**: coalesces by design (multiple marks between flushes = one drawRect),
is per-view (ferro will have exactly one content view, so this is trivial), and survives
runloop modes. Nothing further needed.

---

## 7. Open questions, limitations, follow-ups

In rough priority order for the port:

1. **Retina validation on real hardware** (blocked by VM): backing scale 2.0, drag between
   1x/2x displays, `viewDidChangeBackingProperties` timing, embedded-plist vs bundle behavior
   for scale. Must be verified before shipping; everything needed is already hooked.
2. **Live user-resize modal loop**: real drag resizing runs in `NSEventTrackingRunLoopMode`
   inside `sendEvent`. Our ApplicationDefined doorbells are posted for the default-mode queue;
   whether they queue up until the drag ends (stalled core events, same as Windows) or get
   serviced mid-drag is untested — synthetic input can't operate the resize edge.
   Mitigations if stalling proves real: use a timer-driven periodic drain (timers can be
   registered in all modes), or accept it (a resize drag is seconds at most and ferro-core
   events queue safely). Note: window *moves* are already proven non-blocking (§2.3).
3. **Precise scroll validation** needs trackpad hardware (§3.2 formulas are from docs).
   Also: validate scroll event *delivery* with a physical mouse wheel — untested because no
   input automation works on this VM (`screencapture` broken, `osascript` System Events times
   out, `CGEventPostToPid`/`CGEventPost` silently blocked).
4. **`flagsChanged` delivery** unvalidated for the same reason — handler implemented per docs.
5. **IME / text input**: if ferro ever wants real text fields on macOS, `NSTextInputClient`
   is a chunk of work. Currently all input is game-style; fine.
6. **Metal integration seam** (other workstream owns it): the windowing side provides —
   flipped view, `viewDidChangeBackingProperties`, occlusion gating, drawRect pump. Whether
   to render *inside* drawRect or merely use it as a vsync-ish trigger for a CAMetalLayer
   present is the Metal spike's call; this half supports either.
7. **Multiple windows**: ferro is single-window today; nothing here precludes more, but
   nothing validated it either.
8. **`updateWindows` vs pure autoflush** — documented in §6; if frame-time profiling ever
   shows weirdness, revisit.

---

## 8. Exact build & run commands

```sh
# any demo:
cd spike/macos/win/demoN_xxx
odin build . -out:demoN          # no extra link flags needed for AppKit
./demoN [args]

# with embedded Info.plist (no bundle):
odin build . -out:demo "-extra-linker-flags:-sectcreate __TEXT __info_plist /path/to/Info.plist"

# as a bundle (best activation behavior):
mkdir -p demo.app/Contents/MacOS
cp demo demo.app/Contents/MacOS/
cp Info.plist demo.app/Contents/
open demo.app --args x selftest           # LaunchServices path — fast activation
./demo.app/Contents/MacOS/demo args…      # direct exec — activation needs retry loop, stdout works
```

demo-specific arguments and what they prove are in `spike/macos/win/README.md` and each
demo's header comment.

## 9. Files in this spike

```
spike/macos/win/
  README.md                    — orientation + what to copy
  Info.plist                   — shared minimal sample plist (bundle or -sectcreate embedding)
  demo1_window/main.odin       — minimal NSWindow + correct manual loop (58 lines)
  demo2_input/main.odin        — input handlers, tracking areas, synthetic event posting, retina probes
  demo3_chrome/main.odin       — custom chrome, key-window subclass, self-capture, modal/drag/resize probes
  demo3_chrome/demo3.app/      — example .app bundle (binary + Info.plist)
  demo4_wake/main.odin         — doorbell latency/CPU/per-wake-frame validation
  demo5_render/main.odin       — THE CAPSTONE: integrated render-on-demand architecture
spike/reports/
  phase0-windowing.md          — this file
```

All binaries were left compiled next to the sources for inspection; they're throwaway.
Nothing in this spike is committed.
