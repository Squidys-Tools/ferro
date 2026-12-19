// Demo 4: the background-thread -> main-thread wake mechanism. This is the macOS equivalent
// of ferro.dll's Win32 event handle + MsgWaitForMultipleObjects.
//
// A background thread (standing in for ferro-core inside the dylib) pushes events into a
// thread-safe queue and rings a doorbell. The main thread blocks in the AppKit runloop,
// wakes on either UI input or the doorbell, drains the queue, and "draws" exactly one frame.
//
// Modes (argv[1]):
//   postevent  - doorbell = a synthetic ApplicationDefined NSEvent posted with postEvent  [default]
//   dispatch   - doorbell = dispatch_async_f to the main queue
//   both       - postevent first, then dispatch, so both are measured in one run
//
// What it measures:
//   - wake latency (background ring -> main thread observing the doorbell), target <5 ms
//   - frames drawn per wake (must be exactly 1 — no busy loop)
//   - CPU use while idle: check externally with `ps`/`top` — this process should sit at 0.0%
package demo4

import "base:intrinsics"
import "base:runtime"
import "core:fmt"
import "core:os"
import "core:sync"
import "core:thread"
import "core:time"
import CF "core:sys/darwin/CoreFoundation"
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
// Shared "core" simulation: a mutex-guarded FIFO of fake core events.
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

// ----------------------------------------------------------------------------------------------
// Doorbell implementations.
// ----------------------------------------------------------------------------------------------

main_window: ^NS.Window

// Doorbell A: post a synthetic ApplicationDefined event.
// thread-safety: creating NSEvent objects and postEvent:atStart: is explicitly documented as
// thread-safe (Apple Threading Programming Guide). GLFW, Chromium and JUCE all use exactly this.
wake_postevent :: proc() {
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
		log("wake: otherEventWithType returned nil!")
		return
	}
	NS.Application.sharedApplication()->postEvent(event, false)
}

// Doorbell B: dispatch_async_f to the main queue.
// NOTE: dispatching a block to the main queue does NOT by itself wake a main thread blocked in
// nextEventMatchingMask on some setups — this demo measures whether it does on macOS 26.
foreign import dispatch_lib "system:System.framework"
@(default_calling_convention="c")
foreign dispatch_lib {
	@(link_name="_dispatch_main_q")
	_dispatch_main_q: CF.dispatch_queue_s
}

Wake_Ctx :: struct {
	posted_at: time.Tick,
	label:     cstring,
}

wake_dispatch :: proc(ctx: ^Wake_Ctx) {
	// dispatch_async_f retains nothing; the ctx must stay alive until the work runs.
	// For the spike it leaks 48 bytes per wake — fine, the real port would use a static slot.
	CF.dispatch_async_f(&_dispatch_main_q, ctx, proc "c" (data: rawptr) {
		context = runtime.default_context()
		wctx := cast(^Wake_Ctx)data
		lat := time.duration_milliseconds(time.tick_since(wctx.posted_at))
		log("dispatch block ran on main thread, ring-to-run latency %.2f ms (label=%s)", lat, wctx.label)
	})
}

// ----------------------------------------------------------------------------------------------
// The fake core thread: every 700 ms pushes an event and rings the doorbell.
// ----------------------------------------------------------------------------------------------

Wake_Mode :: enum { postevent, dispatch, both }
mode: Wake_Mode

core_thread_proc :: proc() {
	// every Objective-C thread needs its own autorelease pool
	pool := NS.AutoreleasePool.alloc()->init()
	for i := 1 ;; i += 1 {
		time.sleep(700 * time.Millisecond)
		posted := time.tick_now()
		core_push(fmt.aprintf("core event #%d (fake download progress %d%%)", i, i * 7 % 100, allocator = context.allocator))
		switch mode {
		case .postevent, .both:
			wake_postevent()
		case .dispatch:
			ctx := new(Wake_Ctx, context.allocator)
			ctx.posted_at = posted
			ctx.label = "doorbell"
			wake_dispatch(ctx)
		}
		last_ring_tick = posted
		have_ring = true
	}
	pool->drain()
}

// ----------------------------------------------------------------------------------------------
// Main-thread state: dirty flag, frame counter, latency measurement.
// ----------------------------------------------------------------------------------------------

dirty: bool
frames: int
last_ring_tick: time.Tick
have_ring: bool
wakes: int

main :: proc() {
	start_time = time.tick_now()
	pool := NS.AutoreleasePool.alloc()->init()

	mode = .postevent
	if len(os.args) > 1 {
		switch os.args[1] {
		case "postevent": mode = .postevent
		case "dispatch":  mode = .dispatch
		case "both":      mode = .both
		}
	}
	log("wake mechanism demo, mode=%v", mode)

	app := NS.Application.sharedApplication()
	app->setActivationPolicy(.Regular)

	window := NS.Window.alloc()->initWithContentRect(
		NS.Rect{{100, 100}, {400, 300}},
		{.Titled, .Closable, .Resizable, .Miniaturizable},
		.Buffered,
		false,
	)
	window->setTitle(NS.AT("demo4: wake mechanism"))
	main_window = window

	delegate := NS.application_delegate_register_and_alloc(
		{
			applicationShouldTerminateAfterLastWindowClosed = proc(sender: ^NS.Application) -> bool {
				return true
			},
		},
		"Demo4AppDelegate",
		nil,
	)
	app->setDelegate(delegate)

	window->makeKeyAndOrderFront(nil)
	app->activateIgnoringOtherApps(true)

	// ApplicationDefined events must reach the app; nothing consumes them, which is exactly right —
	// they only need to wake nextEventMatchingMask.

	thread.create_and_start(core_thread_proc)
	dirty = true

	frames_at_last_wake := 0
	for {
		inner_pool := NS.AutoreleasePool.alloc()->init()

		event := app->nextEventMatchingMask(NS.EventMaskAny, NS.Date.distantFuture(), NS.DefaultRunLoopMode, true)
		woke_at := time.tick_now()
		if event != nil {
			etype := event->type()
			if etype == .ApplicationDefined {
				wakes += 1
				lat := time.duration_milliseconds(time.tick_since(last_ring_tick)) if have_ring else 0
				log("WAKE #%d via ApplicationDefined (latency vs last ring ~%.2fms, frames since last wake: %d)",
					wakes, lat, frames - frames_at_last_wake)
				frames_at_last_wake = frames
				// do NOT pass ApplicationDefined to sendEvent — nothing handles it; it is consumed here.
			} else {
				app->sendEvent(event)
				app->updateWindows()
			}
		}

		// drain the fake core queue: the exact shape of ferro's `for event in core_poll(&app.core)`
		for item in core_drain() {
			log("  drained: %s", item)
			delete(item)
			dirty = true
		}

		if dirty {
			frames += 1
			log("frame #%d drawn (only because dirty)", frames)
			dirty = false
		}

		inner_pool->drain()
	}

	pool->drain()
}
