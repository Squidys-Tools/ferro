// Demo 1: the smallest possible Odin program that opens an NSWindow with hand-written Cocoa.
// No SDL/GLFW, no Metal, no bundle. Run from the build directory:
//   odin build . -out:demo1 && ./demo1
package demo1

import "base:runtime"
import "core:fmt"
import NS "vendor:darwin/AppKit"

main :: proc() {
	// An autorelease pool must exist before any Objective-C object is created.
	pool := NS.AutoreleasePool.alloc()->init()

	// NSApplication must exist before windows; .Regular gives a dock icon + normal activation.
	app := NS.Application.sharedApplication()
	app->setActivationPolicy(.Regular)

	window := NS.Window.alloc()->initWithContentRect(
		NS.Rect{{100, 100}, {640, 480}},
		{.Titled, .Closable, .Resizable, .Miniaturizable},
		.Buffered,
		false,
	)
	window->setTitle(NS.AT("demo1: plain NSWindow"))
	window->setMinSize(NS.Size{320, 240})

	window->makeKeyAndOrderFront(nil)
	app->activateIgnoringOtherApps(true)

	fmt.println("backingScaleFactor:", window->backingScaleFactor())
	fmt.println("runloop starting")

	// Manual event loop (not [NSApp run]): like ferro's main loop on Windows, this is the shape
	// the real port needs so it can interleave core-event polling and render-on-demand.
	//
	// Two important details, both validated in demo3:
	//   * each iteration needs its OWN autorelease pool — events autorelease objects;
	//   * applicationShouldTerminateAfterLastWindowClosed never fires in a manual loop
	//     (it's [NSApplication run] machinery), so lifetime must be managed explicitly.
	for {
		inner_pool := NS.AutoreleasePool.alloc()->init()
		event := app->nextEventMatchingMask(NS.EventMaskAny, NS.Date.distantFuture(), NS.DefaultRunLoopMode, true)
		if event != nil {
			app->sendEvent(event)
			app->updateWindows()
		}
		inner_pool->drain()
	}

	// unreachable, but for completeness:
	pool->drain()
}
