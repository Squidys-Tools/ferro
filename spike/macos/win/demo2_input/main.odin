// Demo 2: custom NSView subclass receiving input events, retina probing, self-capture.
//
// What this proves:
//  - registering an NSView subclass at runtime with objc_allocateClassPair/class_addMethod,
//    implementing event handlers (mouseDown, scrollWheel, keyDown, flagsChanged, drawRect, ...)
//  - flipped (top-left origin) coordinates like Windows client coords
//  - tracking areas for mouseEntered/Exited/Moved
//  - backingScaleFactor + viewDidChangeBackingProperties for Retina
//  - self-capture of the window backing store to PNG (proves backing pixel size)
//
// Events are logged to stdout with millisecond timestamps. Run it, click/type/scroll in the window.
package demo2

import "base:intrinsics"
import "base:runtime"
import "core:fmt"
import "core:os"
import posix "core:sys/posix"
import "core:time"
import NS "vendor:darwin/AppKit"
import ObjC "core:sys/darwin/ObjectiveC"
import CF "core:sys/darwin/CoreFoundation"
import CG "core:sys/darwin/CoreGraphics"

msgSend :: intrinsics.objc_send

start_time: time.Tick
elapsed_ms :: proc() -> f64 {
	return time.duration_milliseconds(time.tick_since(start_time))
}

log :: proc(format: string, args: ..any) {
	fmt.printf("[%8.1fms] ", elapsed_ms())
	fmt.printf(format, ..args)
	fmt.println()
}

// -----------------------------------------------------------------------------------------
// The custom view: registered once with the Objective-C runtime.
// State is global for the spike; the real port will pass its App pointer through indexed ivars.
// -----------------------------------------------------------------------------------------

frame_count: int
backing_moves: int

demo_view_class :: proc() -> ObjC.Class {
	if cls := ObjC.objc_lookUpClass("FerroDemoView"); cls != nil {
		return cls
	}
	cls := ObjC.objc_allocateClassPair(intrinsics.objc_find_class("NSView"), "FerroDemoView", 0)

	// NOTE on type encodings: the first two params are always self (id '@') and _cmd (SEL ':').
	//   v@:            void, no extra args
	//   v@:@           void, one object arg (NSEvent *)
	//   v@:{CGRect=..} void, one CGRect arg (drawRect:)
	//   B@:            BOOL return, no args

	is_flipped :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool {
		context = runtime.default_context()
		return true // top-left origin, matching ferro's Windows coordinate model
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("isFlipped"), auto_cast is_flipped, "B@:")

	accepts_first_responder :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool {
		context = runtime.default_context()
		return true // needed or keyDown never arrives
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("acceptsFirstResponder"), auto_cast accepts_first_responder, "B@:")

	update_tracking_areas :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) {
		context = runtime.default_context()
		// Re-create the tracking area whenever the view resizes/reparents. Using .InVisibleRect
		// means AppKit keeps the area in sync with the visible rect automatically, but we still
		// must (re)add it here because tracking areas don't survive superview/frame changes.
		// (NSView's own updateTrackingAreas is empty, so not calling super is safe here.)
		view := cast(^NS.View)self
		areas := view->trackingAreas()
		count := areas->count()
		for i in 0 ..< count {
			view->removeTrackingArea(cast(^NS.TrackingArea)areas->objectAtIndex(i))
		}
		area := NS.TrackingArea.alloc()->initWithRect(
			NS.Rect{}, // ignored with .InVisibleRect
			{.MouseEnteredAndExited, .MouseMoved, .ActiveInKeyWindow, .InVisibleRect, .EnabledDuringMouseDrag},
			view,
			nil,
		)
		view->addTrackingArea(area)
		area->release()
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("updateTrackingAreas"), auto_cast update_tracking_areas, "v@:")

	draw_rect :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, dirty: NS.Rect) {
		context = runtime.default_context()
		frame_count += 1
		view := cast(^NS.View)self
		bounds := view->bounds()
		// fill background: dark like ferro
		NS.Color.colorWithSRGBRed(0.11, 0.11, 0.13, 1.0)->set()
		NS.BezierPath.fillRect(bounds)
		// accent square in the top-left 100x100 points so scale/position is visible
		NS.Color.colorWithSRGBRed(0.9, 0.4, 0.2, 1.0)->set()
		NS.BezierPath.fillRect(NS.Rect{{20, 20}, {100, 100}})
		log("drawRect #%d dirty=(%.1f,%.1f %.1fx%.1f) bounds=%.0fx%.0f", frame_count,
			dirty.origin.x, dirty.origin.y, dirty.size.width, dirty.size.height,
			bounds.size.width, bounds.size.height)
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("drawRect:"), auto_cast draw_rect, "v@:{CGRect={CGPoint=dd}{CGSize=dd}}")

	backing_changed :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) {
		context = runtime.default_context()
		backing_moves += 1
		view := cast(^NS.View)self
		win := view->window()
		scale := win->backingScaleFactor() if win != nil else 0
		backing := view->convertRectToBacking(view->bounds())
		log("viewDidChangeBackingProperties #%d scale=%.2f backingBounds=%.0fx%.0f", backing_moves, scale, backing.size.width, backing.size.height)
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("viewDidChangeBackingProperties"), auto_cast backing_changed, "v@:")

	// ---- mouse ----
	mouse_down :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		p := (cast(^NS.View)self)->convertPoint_fromView(event->locationInWindow(), nil)
		log("mouseDown pos=(%.1f,%.1f) clickCount=%d (%s)", p.x, p.y, event->clickCount(),
			"double" if event->clickCount() == 2 else "single")
	}
	mouse_up :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		p := (cast(^NS.View)self)->convertPoint_fromView(event->locationInWindow(), nil)
		log("mouseUp pos=(%.1f,%.1f)", p.x, p.y)
	}
	mouse_dragged :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		p := (cast(^NS.View)self)->convertPoint_fromView(event->locationInWindow(), nil)
		log("mouseDragged pos=(%.1f,%.1f)", p.x, p.y)
	}
	right_mouse_down :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		p := (cast(^NS.View)self)->convertPoint_fromView(event->locationInWindow(), nil)
		log("rightMouseDown pos=(%.1f,%.1f)", p.x, p.y)
	}
	right_mouse_up :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		log("rightMouseUp")
	}
	mouse_moved :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		p := (cast(^NS.View)self)->convertPoint_fromView(event->locationInWindow(), nil)
		log("mouseMoved pos=(%.1f,%.1f)", p.x, p.y)
	}
	mouse_entered :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		log("mouseEntered")
	}
	mouse_exited :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		log("mouseExited")
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseDown:"), auto_cast mouse_down, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseUp:"), auto_cast mouse_up, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseDragged:"), auto_cast mouse_dragged, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("rightMouseDown:"), auto_cast right_mouse_down, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("rightMouseUp:"), auto_cast right_mouse_up, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseMoved:"), auto_cast mouse_moved, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseEntered:"), auto_cast mouse_entered, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseExited:"), auto_cast mouse_exited, "v@:@")

	// ---- scroll wheel: THE macOS input difference ----
	scroll_wheel :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		precise := event->hasPreciseScrollingDeltas()
		log("scrollWheel delta=(%.2f,%.2f) scrolling=(%.3f,%.3f) precise=%v phase=%v momentum=%v",
			event->deltaX(), event->deltaY(),
			event->scrollingDeltaX(), event->scrollingDeltaY(),
			precise, event->phase(), event->momentumPhase())
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("scrollWheel:"), auto_cast scroll_wheel, "v@:@")

	// ---- keyboard ----
	key_down :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		chars := event->characters()
		unmod := event->charactersIgnoringModifiers()
		log("keyDown keyCode=0x%02x chars=%q unmod=%q repeat=%v mods=%v",
			event->keyCode(),
			chars->odinString() if chars != nil else "",
			unmod->odinString() if unmod != nil else "",
			event->isARepeat(), event->modifierFlags())
	}
	key_up :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		log("keyUp keyCode=0x%02x", event->keyCode())
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("keyDown:"), auto_cast key_down, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("keyUp:"), auto_cast key_up, "v@:@")

	// ferro tracks modifiers itself (synthetic input doesn't move the real key state);
	// on macOS the equivalent is flagsChanged + the modifierFlags bitset carried by every event.
	flags_changed :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		mods := event->modifierFlags()
		log("flagsChanged keyCode=0x%02x shift=%v ctrl=%v opt=%v cmd=%v",
			event->keyCode(),
			.Shift in mods, .Control in mods, .Option in mods, .Command in mods)
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("flagsChanged:"), auto_cast flags_changed, "v@:@")

	ObjC.objc_registerClassPair(cls)
	return cls
}

// -----------------------------------------------------------------------------------------
// Selftest: post synthetic events in-process (no accessibility permissions needed) to prove
// the whole pipeline end-to-end. This is also the exact technique ferro can reuse for its
// programmatic UI control on macOS (equivalent of ferro ui click/type on Windows).
// -----------------------------------------------------------------------------------------

post_mouse :: proc(app: ^NS.Application, window: ^NS.Window, type: NS.EventType, x, y: f64, clicks: NS.Integer) {
	event := NS.Event.mouseEventWithType(
		type,
		CG.Point{x, y}, // window-relative (empirically: see log output)
		{},
		0, // timestamp: NSEvent timestamps are seconds since system startup; 0 is fine for synthetic input
		window->windowNumber(),
		nil,
		0,
		clicks,
		1.0,
	)
	app->postEvent(event, false)
}

post_key :: proc(app: ^NS.Application, window: ^NS.Window, down: bool, keycode: u16, mods: NS.EventModifierFlags, chars: string) {
	cs := NS.String.alloc()->initWithOdinString(chars)
	event := NS.Event.keyEventWithType(
		.KeyDown if down else .KeyUp,
		CG.Point{100, 100},
		mods,
		0,
		window->windowNumber(),
		nil,
		cs,
		cs,
		false,
		keycode,
	)
	cs->release()
	app->postEvent(event, false)
}

post_scroll_pixels :: proc(app: ^NS.Application, x, y: i32) {
	// CGEvent scroll with pixel units (what a trackpad generates) -> hasPreciseScrollingDeltas should be true.
	// CG coordinates are GLOBAL screen coordinates, not window-relative — so it lands wherever the pointer is.
	cg := CG.EventCreateScrollWheelEvent(nil, .Pixel, 2, y, x)
	if cg == nil {
		log("selftest: CGEventCreateScrollWheelEvent returned nil")
		return
	}
	event := NS.Event.eventWithCGEvent(cg)
	CF.Release(auto_cast cg)
	if event == nil {
		log("selftest: eventWithCGEvent returned nil for scroll")
		return
	}
	app->postEvent(event, false)
}

post_scroll_lines :: proc(app: ^NS.Application, x, y: i32) {
	cg := CG.EventCreateScrollWheelEvent(nil, .Line, 2, y, x)
	if cg == nil {return}
	event := NS.Event.eventWithCGEvent(cg)
	CF.Release(auto_cast cg)
	if event == nil {return}
	app->postEvent(event, false)
}



selftest_window: ^NS.Window
selftest_app: ^NS.Application

run_selftest :: proc(app: ^NS.Application, window: ^NS.Window) {
	// Mouse events: window-relative coordinates (verified by the view's own logging).
	post_mouse(app, window, .MouseMoved, 200, 150, 0)
	post_mouse(app, window, .LeftMouseDown, 200, 150, 1)
	post_mouse(app, window, .LeftMouseUp, 200, 150, 1)
	post_mouse(app, window, .LeftMouseDown, 200, 150, 2) // clickCount=2 = double click
	post_mouse(app, window, .LeftMouseUp, 200, 150, 2)
	post_mouse(app, window, .RightMouseDown, 200, 150, 1)
	post_mouse(app, window, .RightMouseUp, 200, 150, 1)
	// Keyboard: 'a' (keyCode 0x00) plain, then Cmd+C (0x08) with .Command.
	post_key(app, window, true, 0x00, {}, "a")
	post_key(app, window, false, 0x00, {}, "a")
	post_key(app, window, true, 0x08, {.Command}, "c")
	post_key(app, window, false, 0x08, {.Command}, "c")
	post_key(app, window, true, 0x33, {}, "\x7f") // backspace/delete
	// Scroll: trackpad-style pixel deltas, then mouse-wheel-style line deltas.
	// NOTE: NSEvent.eventWithCGEvent + postEvent does NOT route scroll events to a window
	// (CG scroll events carry no windowNumber). CGEventPostToPid injects them into the HID
	// stream for this process instead — no accessibility permission needed for own-pid.
	pid := posix.getpid()
	cg_px := CG.EventCreateScrollWheelEvent(nil, .Pixel, 2, -7, 10)
	if cg_px != nil {
		CG.EventSetLocation(cg_px, CG.Point{300, 300}) // global screen coords
		CG.EventPostToPid(pid, cg_px)
		CF.Release(auto_cast cg_px)
	}
	cg_lines := CG.EventCreateScrollWheelEvent(nil, .Line, 2, 0, 3)
	if cg_lines != nil {
		CG.EventSetLocation(cg_lines, CG.Point{300, 300})
		CG.EventPostToPid(pid, cg_lines)
		CF.Release(auto_cast cg_lines)
	}
	// Modifier test: flagsChanged events can't be synthesized as NSEvent, but CG keyboard
	// events for modifier keys can. Shift (keyCode 0x38) down+up:
	shift_down := CG.EventCreateKeyboardEvent(nil, 0x38, true)
	if shift_down != nil {
		CG.EventPostToPid(pid, shift_down)
		CF.Release(auto_cast shift_down)
	}
	shift_up := CG.EventCreateKeyboardEvent(nil, 0x38, false)
	if shift_up != nil {
		CG.EventPostToPid(pid, shift_up)
		CF.Release(auto_cast shift_up)
	}
	// Isolation test: a plain keyDown for 'b' (0x0B) via CGEventPostToPid — if this keyDown
	// never arrives in the log, CGEvent posting to own pid is blocked entirely on this system.
	b_down := CG.EventCreateKeyboardEvent(nil, 0x0B, true)
	if b_down != nil {
		CG.EventPostToPid(pid, b_down)
		CF.Release(auto_cast b_down)
	}
	// Same event via the HID event tap (needs the process to be trusted for input on some systems).
	b2_down := CG.EventCreateKeyboardEvent(nil, 0x0B, true)
	if b2_down != nil {
		CG.EventPost(.HIDEventTap, b2_down)
		CF.Release(auto_cast b2_down)
	}
	log("selftest: posted all synthetic events")
}

// -----------------------------------------------------------------------------------------

main :: proc() {
	start_time = time.tick_now()
	pool := NS.AutoreleasePool.alloc()->init()

	app := NS.Application.sharedApplication()
	app->setActivationPolicy(.Regular)

	window := NS.Window.alloc()->initWithContentRect(
		NS.Rect{{100, 100}, {800, 600}},
		{.Titled, .Closable, .Resizable, .Miniaturizable},
		.Buffered,
		false,
	)
	window->setTitle(NS.AT("demo2: input + retina probe"))
	window->setMinSize(NS.Size{400, 300})
	window->setAcceptsMouseMovedEvents(true)

	// Instantiate the custom view. class_createInstance calls [cls alloc]; then initWithFrame.
	cls := demo_view_class()
	obj := ObjC.class_createInstance(cls, 0)
	view := (cast(^NS.View)obj)->initWithFrame(NS.Rect{{0, 0}, {800, 600}})
	window->setContentView(view)
	window->makeFirstResponder(view)

	delegate := NS.application_delegate_register_and_alloc(
		{
			applicationShouldTerminateAfterLastWindowClosed = proc(sender: ^NS.Application) -> bool {
				return true
			},
		},
		"Demo2AppDelegate",
		nil,
	)
	app->setDelegate(delegate)

	window->makeKeyAndOrderFront(nil)
	app->activateIgnoringOtherApps(true)

	// Selftest: after 1 s of quiet, fire synthetic events through the same pipeline.
	// `odin build . -out:demo2 && ./demo2 selftest` — otherwise only real input.
	selftest := len(os.args) > 1 && os.args[1] == "selftest"
	if selftest {
		selftest_window = window
		selftest_app = app
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(1.0, false, intrinsics.objc_block(
			proc "c" (timer: ^NS.Timer) {
				context = runtime.default_context()
				log("selftest: firing")
				run_selftest(selftest_app, selftest_window)
			},
		))
	}

	log("backingScaleFactor=%.2f", window->backingScaleFactor())
	screen := window->screen()
	if screen != nil {
		log("screen frame=%.0fx%.0f backingScaleFactor=%.2f",
			screen->frame().size.width, screen->frame().size.height, screen->backingScaleFactor())
	}

	for {
		inner_pool := NS.AutoreleasePool.alloc()->init()
		event := app->nextEventMatchingMask(NS.EventMaskAny, NS.Date.distantFuture(), NS.DefaultRunLoopMode, true)
		if event != nil {
			app->sendEvent(event)
			app->updateWindows()
		}
		inner_pool->drain()
	}

	pool->drain()
}
