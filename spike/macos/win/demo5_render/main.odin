// Demo 5: render-on-demand — the capstone. This is the frame-pump architecture the real ferro
// macOS port should copy, combining:
//
//   * the manual nextEventMatchingMask loop (demo1)
//   * the ApplicationDefined doorbell for core->UI wakeups (demo4)
//   * doorbell coalescing with an atomic flag, so a burst of core events is ONE wake
//   * AppKit's deferred-draw pipeline as the frame pump: state changes -> setNeedsDisplay(true)
//     -> app->updateWindows() -> exactly one drawRect
//   * a dirty model: no state change -> no setNeedsDisplay -> no drawRect -> no frame at all
//
// The script (a background thread standing in for ferro-core, plus two timers):
//   t+0.5s  burst of 5 events as fast as possible    -> expect 1 wake, 1 frame total
//   t+1.5s  3 events spaced 300ms apart              -> expect 3 wakes, 3 frames
//   t+3.2s  burst of 5 with doorbell coalescing OFF  -> expect redundant empty wakes
//   then the core goes silent                        -> measure idle CPU externally (ps)
//   t+5.0s  E1: setNeedsDisplay WITHOUT any following updateWindows for 2 seconds
//   t+7.0s  E2: miniaturize, push a core event while miniaturized, restore at t+8.5s
//   t+9.5s  auto-quit
//
// Experiments E1/E2 answer integration questions for the port:
//   E1: does the runloop flush needsDisplay by itself, or is updateWindows required?
//   E2: does drawRect happen for a miniaturized window? (full occlusion can't be provoked
//       programmatically — miniaturize is the closest testable proxy)
//
// Frame discipline is proven by the logs: every drawRect is numbered and tied to the state
// change that caused it. Any unexpected drawRect is a render-on-demand violation.
package demo5

import "base:intrinsics"
import "base:runtime"
import "core:fmt"
import "core:os"
import "core:sync"
import "core:thread"
import "core:time"
import CG "core:sys/darwin/CoreGraphics"
import ObjC "core:sys/darwin/ObjectiveC"
import NS "vendor:darwin/AppKit"

start_time: time.Tick
elapsed_ms :: proc() -> f64 {
	return time.duration_milliseconds(time.tick_since(start_time))
}
log :: proc(format: string, args: ..any) {
	fmt.printf("[%9.2fms] ", elapsed_ms())
	fmt.printf(format, ..args)
	fmt.println()
}

// ----------------------------------------------------------------------------------------------
// Shared fake core: mutex-guarded FIFO + atomic doorbell.
// ----------------------------------------------------------------------------------------------

core_mutex: sync.Mutex
core_queue: [dynamic]string

core_push :: proc(s: string) {
	sync.mutex_lock(&core_mutex)
	append(&core_queue, s)
	sync.mutex_unlock(&core_mutex)
}

core_drain :: proc(allocator := context.temp_allocator) -> []string {
	sync.mutex_lock(&core_mutex)
	out := make([]string, len(core_queue), allocator)
	copy(out, core_queue[:])
	clear(&core_queue)
	sync.mutex_unlock(&core_mutex)
	return out
}

// Doorbell state: an atomic wake-pending flag so a burst of core events rings exactly once.
// 0 = main loop is sleeping or has consumed the wake; 1 = wake already posted, don't repost.
// This mirrors ferro.dll's auto-reset Win32 event semantics one-for-one.
wake_pending: u32
coalescing_enabled := true

main_window: ^NS.Window
main_view: ^NS.View

ring_doorbell :: proc() {
	old := sync.atomic_exchange(&wake_pending, 1)
	if coalescing_enabled && old != 0 {
		return // a wake is already queued; the main loop drains everything when it fires
	}
	event := NS.Event.otherEventWithType(
		.ApplicationDefined,
		CG.Point{0, 0},
		{},
		0,
		main_window->windowNumber() if main_window != nil else 0,
		nil,
		0, 0, 0,
	)
	if event == nil {
		log("doorbell: otherEventWithType returned nil!")
		return
	}
	NS.Application.sharedApplication()->postEvent(event, false)
}

// ----------------------------------------------------------------------------------------------
// The view: one accent square per frame, so wasted frames would even be visible on screen.
// ----------------------------------------------------------------------------------------------

drawrects: int
last_dirty_reason: string

demo_view_class :: proc() -> ObjC.Class {
	if cls := ObjC.objc_lookUpClass("RenderDemoView"); cls != nil {
		return cls
	}
	cls := ObjC.objc_allocateClassPair(intrinsics.objc_find_class("NSView"), "RenderDemoView", 0)

	is_flipped :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool {
		return true
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("isFlipped"), auto_cast is_flipped, "B@:")

	draw_rect :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, dirty: NS.Rect) {
		context = runtime.default_context()
		drawrects += 1
		log("drawRect #%d (reason: %s)", drawrects, last_dirty_reason)
		last_dirty_reason = "unknown/system"
		view := cast(^NS.View)self
		bounds := view->bounds()
		NS.Color.colorWithSRGBRed(0.11, 0.11, 0.13, 1.0)->set()
		NS.BezierPath.fillRect(bounds)
		NS.Color.colorWithSRGBRed(0.9, 0.4, 0.2, 1.0)->set()
		n := drawrects % 20
		for i in 0 ..< n {
			NS.BezierPath.fillRect(NS.Rect{{20 + f64(i) * 14, 20}, {10, 10}})
		}
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("drawRect:"), auto_cast draw_rect, "v@:{CGRect={CGPoint=dd}{CGSize=dd}}")

	ObjC.objc_registerClassPair(cls)
	return cls
}

mark_dirty :: proc(reason: string) {
	last_dirty_reason = reason
	main_view->setNeedsDisplay(true)
}

// ----------------------------------------------------------------------------------------------
// The scripted fake-core thread.
// ----------------------------------------------------------------------------------------------

core_thread_proc :: proc() {
	pool := NS.AutoreleasePool.alloc()->init()

	// Phase 1: burst of 5 core events as fast as the mutex allows -> 1 wake, 1 frame.
	time.sleep(500 * time.Millisecond)
	log("core: pushing burst of 5")
	for i in 1 ..= 5 {
		core_push(fmt.aprintf("burst event %d/5", i, allocator = context.allocator))
		ring_doorbell()
	}

	// Phase 2: three spaced events -> 3 wakes, 3 frames.
	time.sleep(1000 * time.Millisecond)
	for i in 1 ..= 3 {
		core_push(fmt.aprintf("spaced event %d/3", i, allocator = context.allocator))
		ring_doorbell()
		time.sleep(300 * time.Millisecond)
	}

	// Phase 3: disable coalescing, burst again -> expect redundant wakes draining empty queues.
	time.sleep(700 * time.Millisecond)
	coalescing_enabled = false
	log("core: coalescing OFF, pushing burst of 5 (expect redundant wakes)")
	for i in 1 ..= 5 {
		core_push(fmt.aprintf("uncoalesced burst event %d/5", i, allocator = context.allocator))
		ring_doorbell()
	}
	coalescing_enabled = true

	// then silence forever: the process should now sit at 0.0% CPU.
	log("core: going silent — measure idle CPU externally now")
	pool->drain()
}

// ----------------------------------------------------------------------------------------------

wakes: int
loop_iterations: int
should_quit: bool

main :: proc() {
	start_time = time.tick_now()
	pool := NS.AutoreleasePool.alloc()->init()

	app := NS.Application.sharedApplication()
	app->setActivationPolicy(.Regular)

	window := NS.Window.alloc()->initWithContentRect(
		NS.Rect{{100, 100}, {500, 350}},
		{.Titled, .Closable, .Resizable, .Miniaturizable},
		.Buffered,
		false,
	)
	window->setTitle(NS.AT("demo5: render-on-demand"))
	main_window = window

	cls := demo_view_class()
	obj := ObjC.class_createInstance(cls, 0)
	view := (cast(^NS.View)obj)->initWithFrame(NS.Rect{{0, 0}, {500, 350}})
	window->setContentView(view)
	main_view = view

	wdelegate := NS.window_delegate_register_and_alloc(
		{
			windowWillClose = proc(notification: ^NS.Notification) {
				log("windowWillClose — quitting")
				should_quit = true
			},
			windowDidChangeOcclusionState = proc(notification: ^NS.Notification) {
				log("windowDidChangeOcclusionState: raw=0x%x visible=%v", u64(main_window->occlusionState()), (u64(main_window->occlusionState()) & 2) != 0)
			},
			windowDidMiniaturize = proc(notification: ^NS.Notification) {
				log("windowDidMiniaturize")
			},
			windowDidDeminiaturize = proc(notification: ^NS.Notification) {
				log("windowDidDeminiaturize")
			},
		},
		"Demo5WindowDelegate",
		nil,
	)
	window->setDelegate(wdelegate)

	app->finishLaunching()
	window->makeKeyAndOrderFront(nil)
	app->activate()
	app->activateIgnoringOtherApps(true)

	// E1 at t=5s: mark the view dirty and DON'T go through the pump. The loop is idle here
	// (core is silent, no events arriving). If the runloop flushes needsDisplay by itself,
	// a drawRect appears within the next 2 s. If none appears until E2's wake, updateWindows
	// (or an equivalent explicit flush) is required — a critical integration fact.
	NS.Timer.scheduledTimerWithTimeInterval_repeats_block(5.0, false, intrinsics.objc_block(
		proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			log("E1: setNeedsDisplay(true) called directly, no updateWindows — watching for drawRect")
			last_dirty_reason = "E1 direct setNeedsDisplay"
			main_view->setNeedsDisplay(true)
		},
	))

	// E2 at t=7s: miniaturize, push a core event while miniaturized (which DOES go through the
	// pump — the doorbell wakes the loop, the loop calls updateWindows), restore at t=8.5s.
	// Tells us whether a miniaturized/occluded window still spends drawRect work.
	NS.Timer.scheduledTimerWithTimeInterval_repeats_block(7.0, false, intrinsics.objc_block(
		proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			log("E2: miniaturizing window")
			main_window->miniaturize(nil)
			core_push(fmt.aprintf("event pushed while miniaturized", allocator = context.allocator))
			ring_doorbell()
		},
	))
	NS.Timer.scheduledTimerWithTimeInterval_repeats_block(8.3, false, intrinsics.objc_block(
		proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			log("E2: pushing event while FULLY miniaturized (animation done at ~7.7s)")
			core_push(fmt.aprintf("event pushed while fully miniaturized", allocator = context.allocator))
			ring_doorbell()
		},
	))
	NS.Timer.scheduledTimerWithTimeInterval_repeats_block(9.3, false, intrinsics.objc_block(
		proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			log("E2: deminiaturizing window")
			main_window->deminiaturize(nil)
		},
	))

	// auto-quit at t=9.5s: the doorbell wakes the loop so it can observe the flag.
	NS.Timer.scheduledTimerWithTimeInterval_repeats_block(10.8, false, intrinsics.objc_block(
		proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			log("auto-quit: loop iterations=%d wakes=%d drawRects=%d", loop_iterations, wakes, drawrects)
			should_quit = true
			ring_doorbell()
		},
	))

	thread.create_and_start(core_thread_proc)
	last_dirty_reason = "initial display"

	for !should_quit {
		inner_pool := NS.AutoreleasePool.alloc()->init()
		loop_iterations += 1

		event := app->nextEventMatchingMask(NS.EventMaskAny, NS.Date.distantFuture(), NS.DefaultRunLoopMode, true)
		if event != nil {
			if event->type() == .ApplicationDefined {
				wakes += 1
				sync.atomic_store(&wake_pending, 0)
				log("WAKE #%d (doorbell consumed)", wakes)
				// consumed here — NOT passed to sendEvent
			} else {
				app->sendEvent(event)
			}
		}

		// drain the core queue: ferro's `for event in core_poll(&app.core)` shape
		drained := core_drain()
		for item in drained {
			log("  drained: %s", item)
			delete(item)
		}
		if len(drained) > 0 {
			mark_dirty("core events drained")
		}

		// The frame pump. updateWindows flushes all deferred setNeedsDisplay views.
		// If nothing is dirty this is a no-op — no drawRect, no GPU work, no frame.
		// GLFW's cocoa platform loop uses exactly this shape.
		app->updateWindows()

		inner_pool->drain()
	}

	log("shutdown: %d loop iterations, %d wakes, %d drawRects", loop_iterations, wakes, drawrects)
	pool->drain()
}
