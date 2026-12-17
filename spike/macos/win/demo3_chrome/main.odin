// Demo 3: custom window chrome — ferro-style. On Windows ferro drops the system caption with
// WM_NCCALCSIZE and draws its own close/minimize/zoom buttons in a drag-region top bar.
//
// The macOS equivalent demonstrated here:
//   styleMask {Titled, Closable, Miniaturizable, Resizable, FullSizeContentView}
//   + titlebarAppearsTransparent = true + titleVisibility = .Hidden
//   → content view extends under the (invisible) titlebar; system traffic lights optionally
//     hidden; the window keeps native resize edges/corners, corner rounding and shadow.
//
//   Drag region: mouseDown in the top bar calls performWindowDragWithEvent (macOS 10.11+),
//   the modern replacement for movableByWindowBackground.
//
// Self-capture: CGWindowListCreateImage of our own window id (no screen-recording permission
// needed for own windows) → PNG written next to the binary, proving backing pixel size,
// rounded corners and shadow.
//
// argv:  ./demo3 [nativebuttons] [capture]
package demo3

import "base:intrinsics"
import "base:runtime"
import "core:fmt"
import "core:os"
import "core:strings"
import "core:time"
import CF "core:sys/darwin/CoreFoundation"
import CG "core:sys/darwin/CoreGraphics"
import ObjC "core:sys/darwin/ObjectiveC"
import NS "vendor:darwin/AppKit"

start_time: time.Tick
elapsed_ms :: proc() -> f64 {
	return time.duration_milliseconds(time.tick_since(start_time))
}
logfile: ^os.File

log :: proc(format: string, args: ..any) {
	fmt.printf("[%9.2fms] ", elapsed_ms())
	fmt.printf(format, ..args)
	fmt.println()
	if logfile != nil {
		parts := [?]string{fmt.tprintf("[%9.2fms] ", elapsed_ms()), fmt.tprintf(format, ..args), "\n"}
		line, _ := strings.join(parts[:], "", context.temp_allocator)
		os.write(logfile, transmute([]u8)line)
	}
}

// layout constants (points)
TOPBAR_H :: 52.0
BUTTON_R :: 6.0
BUTTON_Y :: 14.0
BUTTON_X0 :: 20.0
BUTTON_GAP :: 20.0

main_window: ^NS.Window
frames: int
resizes: int
live_resizing: bool
draws_during_live_resize: int
activation_logged: bool
should_quit: bool

// -----------------------------------------------------------------------------------------
// Self-capture of our own window: no TCC screen-recording permission needed.
// -----------------------------------------------------------------------------------------

capture_window :: proc(window: ^NS.Window, path: string) {
	id := CG.WindowID(window->windowNumber())
	// CGRectNull-ish: pass an infinite rect meaning "the window's bounds"
	img := CG.WindowListCreateImage(CG.RectNull, .IncludingWindow, id, .BestResolution)
	if img == nil {
		log("capture: CGWindowListCreateImage returned nil")
		return
	}
	w := CG.ImageGetWidth(img)
	h := CG.ImageGetHeight(img)
	rep := NS.BitmapImageRep.alloc()->initWithCGImage(img)
	data := rep->representationUsingType(.PNG, nil)
	if data != nil {
		spath := NS.String.alloc()->initWithOdinString(path)
		ok := data->writeToFile_atomically(spath, true)
		spath->release()
		log("capture: %v, %dx%d pixels written to %s (window frame %.0fx%.0f points)",
			ok, w, h, path, window->frame().size.width, window->frame().size.height)
	} else {
		log("capture: representationUsingType failed")
	}
	rep->release()
	CF.Release(auto_cast img)
}

// -----------------------------------------------------------------------------------------
// The custom content view: draws the top bar and our own traffic lights, handles hit-testing.
// -----------------------------------------------------------------------------------------

demo_view_class :: proc() -> ObjC.Class {
	if cls := ObjC.objc_lookUpClass("ChromeDemoView"); cls != nil {
		return cls
	}
	cls := ObjC.objc_allocateClassPair(intrinsics.objc_find_class("NSView"), "ChromeDemoView", 0)

	is_flipped :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool {
		return true
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("isFlipped"), auto_cast is_flipped, "B@:")

	accepts_first_responder :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool {
		return true
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("acceptsFirstResponder"), auto_cast accepts_first_responder, "B@:")

	draw_rect :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, dirty: NS.Rect) {
		context = runtime.default_context()
		frames += 1
		if live_resizing {draws_during_live_resize += 1}
		view := cast(^NS.View)self
		bounds := view->bounds()

		// page background
		NS.Color.colorWithSRGBRed(0.11, 0.11, 0.13, 1.0)->set()
		NS.BezierPath.fillRect(bounds)

		// top bar strip (the drag region)
		NS.Color.colorWithSRGBRed(0.16, 0.16, 0.19, 1.0)->set()
		NS.BezierPath.fillRect(NS.Rect{{0, 0}, {bounds.size.width, TOPBAR_H}})

		// our own traffic lights (close/minimize/zoom), macOS-style positions, ferro-style flat circles
		colors := [3][3]f64{{0.98, 0.37, 0.35}, {0.98, 0.74, 0.18}, {0.27, 0.78, 0.35}}
		for i in 0 ..< 3 {
			x := BUTTON_X0 + f64(i) * BUTTON_GAP
			NS.Color.colorWithSRGBRed(colors[i].x, colors[i].y, colors[i].z, 1.0)->set()
			path := NS.BezierPath.bezierPathWithOvalInRect(NS.Rect{{x - BUTTON_R, BUTTON_Y - BUTTON_R}, {2 * BUTTON_R, 2 * BUTTON_R}})
			path->fill()
		}

		// frame counter proof-of-work: draw ticks for the last digit of the frame count
		NS.Color.colorWithSRGBRed(0.9, 0.4, 0.2, 1.0)->set()
		n := frames % 10
		for i in 0 ..< n {
			NS.BezierPath.fillRect(NS.Rect{{20 + f64(i) * 8, TOPBAR_H + 20}, {5, 5}})
		}
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("drawRect:"), auto_cast draw_rect, "v@:{CGRect={CGPoint=dd}{CGSize=dd}}")

	mouse_down :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		view := cast(^NS.View)self
		p := view->convertPoint_fromView(event->locationInWindow(), nil)
		win := view->window()
		// NOTE: p is in FLIPPED view coords (top-left origin) because isFlipped=true.
		if p.y < BUTTON_Y + BUTTON_R + 4 {
			for i in 0 ..< 3 {
				x := BUTTON_X0 + f64(i) * BUTTON_GAP
				dx, dy := p.x - x, p.y - BUTTON_Y
				if dx*dx + dy*dy < (BUTTON_R + 4) * (BUTTON_R + 4) {
					switch i {
					case 0:
						log("chrome button: CLOSE")
						win->performClose(nil)
						log("after performClose: isVisible=%v isKeyWindow=%v isReleasedWhenClosed=%v",
							win->isVisible(), win->isKeyWindow(), win->isReleasedWhenClosed())
					case 1:
						log("chrome button: MINIMIZE")
						win->performMiniaturize(nil)
					case 2:
						log("chrome button: ZOOM")
						win->performZoom(nil)
					}
					return
				}
			}
		}
		if p.y < TOPBAR_H {
			// drag region: the macOS-native window move, equivalent to HTCAPTION on Windows.
			log("topbar: performWindowDragWithEvent")
			win->performWindowDragWithEvent(event)
			return
		}
		log("mouseDown content pos=(%.1f,%.1f)", p.x, p.y)
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseDown:"), auto_cast mouse_down, "v@:@")

	ObjC.objc_registerClassPair(cls)
	return cls
}

// -----------------------------------------------------------------------------------------
// NSWindow subclass: overriding canBecomeKeyWindow/canBecomeMainWindow is REQUIRED for custom
// chrome. Empirically (macOS 26): hiding the system traffic lights makes the stock NSWindow
// refuse key/main status, and non-key windows don't deliver mouse events to views normally.
// -----------------------------------------------------------------------------------------

ferro_window_class :: proc() -> ObjC.Class {
	if cls := ObjC.objc_lookUpClass("FerroDemoWindow"); cls != nil {
		return cls
	}
	cls := ObjC.objc_allocateClassPair(intrinsics.objc_find_class("NSWindow"), "FerroDemoWindow", 0)

	can_become_key :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool {
		return true
	}
	can_become_main :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool {
		return true
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("canBecomeKeyWindow"), auto_cast can_become_key, "B@:")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("canBecomeMainWindow"), auto_cast can_become_main, "B@:")

	ObjC.objc_registerClassPair(cls)
	return cls
}

// -----------------------------------------------------------------------------------------

main :: proc() {
	start_time = time.tick_now()
	pool := NS.AutoreleasePool.alloc()->init()
	logfile, _ = os.create("/tmp/demo3_log.txt")

	native_buttons := false
	do_capture := false
	for arg in os.args[1:] {
		if arg == "nativebuttons" {native_buttons = true}
		if arg == "capture" {do_capture = true}
	}

	app := NS.Application.sharedApplication()
	app->setActivationPolicy(.Regular)

	// The style mask: keep Titled (needed for resize+corner radius), add FullSizeContentView
	// so the content extends under the titlebar area.
	plain := false
	for arg in os.args[1:] {
		if arg == "plain" {plain = true}
	}
	style := NS.WindowStyleMask{.Titled, .Closable, .Miniaturizable, .Resizable}
	if !plain {
		style += {.FullSizeContentView}
	}
	wobj := ObjC.class_createInstance(ferro_window_class(), 0)
	window := (cast(^NS.Window)wobj)->initWithContentRect(
		NS.Rect{{100, 100}, {700, 500}},
		style,
		.Buffered,
		false,
	)
	window->setTitle(NS.AT("demo3: custom chrome"))
	window->setTitlebarAppearsTransparent(true)
	window->setTitleVisibility(.Hidden)
	window->setMinSize(NS.Size{400, 300})
	main_window = window

	// Hide the system traffic lights: ferro draws its own window buttons.
	// (argv "nativebuttons" skips this to compare.)
	if !native_buttons {
		buttons := [?]NS.WindowButton{.CloseButton, .MiniaturizeButton, .ZoomButton}
	for b in buttons {
			btn := window->standardWindowButton(b)
			if btn != nil {btn->setHidden(true)}
		}
		log("system traffic lights hidden")
	}

	cls := demo_view_class()
	obj := ObjC.class_createInstance(cls, 0)
	view := (cast(^NS.View)obj)->initWithFrame(NS.Rect{{0, 0}, {700, 500}})
	window->setContentView(view)
	window->makeFirstResponder(view)

	// window delegate: live-resize investigation + quit-on-close
	wdelegate := NS.window_delegate_register_and_alloc(
		{
			windowWillStartLiveResize = proc(notification: ^NS.Notification) {
				live_resizing = true
				draws_during_live_resize = 0
				log("windowWillStartLiveResize")
			},
			windowDidEndLiveResize = proc(notification: ^NS.Notification) {
				live_resizing = false
				log("windowDidEndLiveResize: %d drawRect calls happened during live resize, %d resizes", draws_during_live_resize, resizes)
			},
			windowWillClose = proc(notification: ^NS.Notification) {
				// IMPORTANT: with a hand-rolled nextEventMatchingMask loop (instead of
				// [NSApplication run]), the automatic applicationShouldTerminateAfterLastWindowClosed
				// machinery never runs. Lifecycle is the app's own job — exactly what ferro wants.
				log("windowWillClose notification — quitting manual loop")
				should_quit = true
			},
			windowDidResize = proc(notification: ^NS.Notification) {
				resizes += 1
				log("windowDidResize #%d (inLiveResize=%v)", resizes, live_resizing)
			},
		},
		"Demo3WindowDelegate",
		nil,
	)
	window->setDelegate(wdelegate)

	adelegate := NS.application_delegate_register_and_alloc(
		{
			applicationShouldTerminateAfterLastWindowClosed = proc(sender: ^NS.Application) -> bool {
				return true
			},
		},
		"Demo3AppDelegate",
		nil,
	)
	app->setDelegate(adelegate)

	app->finishLaunching()
	window->makeKeyAndOrderFront(nil)
	app->activate()
	app->activateIgnoringOtherApps(true)

	NS.Timer.scheduledTimerWithTimeInterval_repeats_block(0.25, true, intrinsics.objc_block(
		proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			appx := NS.Application.sharedApplication()
			if !appx->isActive() {
				// Bare binaries launched direct-exec activate late or never on the first
				// request; keep retrying until LaunchServices grants activation.
				appx->activate()
				appx->activateIgnoringOtherApps(true)
				main_window->makeKeyAndOrderFront(nil)
			} else if !activation_logged {
				activation_logged = true
				log("app active, key=%v (activation took %.0f ms)", main_window->isKeyWindow(), elapsed_ms())
				timer->invalidate()
			}
		},
	))

	log("backingScaleFactor=%.2f contentLayoutRect=%v", window->backingScaleFactor(), window->contentLayoutRect())

	// self-capture after 1.5 s
	if do_capture {
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(1.5, false, intrinsics.objc_block(
			proc "c" (timer: ^NS.Timer) {
				context = runtime.default_context()
				capture_window(main_window, "/tmp/demo3_window.png")
			},
		))
	}

	// Behavioral test for hidden system buttons: post a click exactly on the close circle.
	// If the system close button is still visible/active, it consumes the event and the view
	// never logs "chrome button: CLOSE". If hidden, our view receives it.
	// NSEvent locations are in window coordinates with BOTTOM-left origin.
	do_selftest := false
	for arg in os.args[1:] {
		if arg == "selftest" {do_selftest = true}
	}
	if do_selftest {
		post_click :: proc(x, y: f64) {
			app2 := NS.Application.sharedApplication()
			wnum := main_window->windowNumber()
			down := NS.Event.mouseEventWithType(.LeftMouseDown, CG.Point{x, y}, {}, 0, wnum, nil, 0, 1, 1.0)
			up := NS.Event.mouseEventWithType(.LeftMouseUp, CG.Point{x, y}, {}, 0, wnum, nil, 0, 1, 1.0)
			app2->postEvent(down, false)
			app2->postEvent(up, false)
		}
		// Window event coordinates cover the FRAME height (which includes the invisible
		// titlebar area in FullSizeContentView windows). View-flipped y is frame_h - y.
		// Phase 1 (t=1.0s): click in content, far from the topbar.
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(1.0, false, intrinsics.objc_block(
			proc "c" (timer: ^NS.Timer) {
				context = runtime.default_context()
				h := main_window->frame().size.height
				log("selftest phase 1: content click")
				post_click(350, h - 250)
			},
		))
		// Phase 2 (t=1.6s): click in the drag region (topbar, away from the buttons).
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(1.6, false, intrinsics.objc_block(
			proc "c" (timer: ^NS.Timer) {
				context = runtime.default_context()
				h := main_window->frame().size.height
				log("selftest phase 2: topbar drag-region click")
				post_click(300, h - 30)
			},
		))
		// Phase 3 (t=2.4s): click exactly on the close circle. Window closes, app exits.
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(2.4, false, intrinsics.objc_block(
			proc "c" (timer: ^NS.Timer) {
				context = runtime.default_context()
				h := main_window->frame().size.height
				log("selftest phase 3: close-button click")
				post_click(BUTTON_X0, h - BUTTON_Y)
			},
		))
	}

	// Programmatic-resize simulation after 2.5 s: 40 small size steps, like a user drag,
	// to count how drawRect behaves during continuous resizing.
	do_resizeprobe := false
	for arg in os.args[1:] {
		if arg == "resizeprobe" {do_resizeprobe = true}
	}
	do_modaltest := false
	for arg in os.args[1:] {
		if arg == "modaltest" {do_modaltest = true}
	}
	if do_modaltest {
		// t=1.0s: press on the topbar (no release!) -> performWindowDragWithEvent enters its modal loop
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(1.0, false, intrinsics.objc_block(
			proc "c" (timer: ^NS.Timer) {
				context = runtime.default_context()
				h := main_window->frame().size.height
				wnum := main_window->windowNumber()
				down := NS.Event.mouseEventWithType(.LeftMouseDown, CG.Point{300, h - 30}, {}, 0, wnum, nil, 0, 1, 1.0)
				log("modaltest: posting topbar mouseDown (no up yet)")
				NS.Application.sharedApplication()->postEvent(down, false)
			},
		))
		// t=1.7s: ring a doorbell from a background thread (core-event stand-in)
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(1.7, false, intrinsics.objc_block(
			proc "c" (timer: ^NS.Timer) {
				context = runtime.default_context()
				log("modaltest: posting ApplicationDefined doorbell")
				ev := NS.Event.otherEventWithType(.ApplicationDefined, CG.Point{0, 0}, {}, 0, main_window->windowNumber(), nil, 0, 0, 0)
				NS.Application.sharedApplication()->postEvent(ev, false)
			},
		))
		// t=2.4s: release the mouse -> drag ends
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(2.4, false, intrinsics.objc_block(
			proc "c" (timer: ^NS.Timer) {
				context = runtime.default_context()
				h := main_window->frame().size.height
				wnum := main_window->windowNumber()
				up := NS.Event.mouseEventWithType(.LeftMouseUp, CG.Point{300, h - 30}, {}, 0, wnum, nil, 0, 1, 1.0)
				log("modaltest: posting mouseUp (drag should end)")
				NS.Application.sharedApplication()->postEvent(up, false)
			},
		))
	}
	if do_resizeprobe {
	NS.Timer.scheduledTimerWithTimeInterval_repeats_block(2.5, false, intrinsics.objc_block(
		proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			frames_before := frames
			f := main_window->frame()
			steps := 40
			for i in 0 ..< steps {
				w := f.size.width + f64(i) * 2
				h := f.size.height + f64(i) * 1.5
				main_window->setFrame_display(NS.Rect{f.origin, {w, h}}, true)
				// pump one event so the runloop can deliver drawRect between steps
				ev := NS.Application.sharedApplication()->nextEventMatchingMask(NS.EventMaskAny, nil, NS.DefaultRunLoopMode, true)
				if ev != nil {NS.Application.sharedApplication()->sendEvent(ev)}
			}
			log("programmatic resize: %d drawRect calls across %d size steps", frames - frames_before, steps)
		},
	))
	}

	for !should_quit {
		inner_pool := NS.AutoreleasePool.alloc()->init()
		event := app->nextEventMatchingMask(NS.EventMaskAny, NS.Date.distantFuture(), NS.DefaultRunLoopMode, true)
		if event != nil {
			if event->type() == .ApplicationDefined {
				log("loop: consumed ApplicationDefined doorbell")
			} else {
				app->sendEvent(event)
			}
			app->updateWindows()
		}
		inner_pool->drain()
	}
	log("main loop exited cleanly")

	pool->drain()
}
