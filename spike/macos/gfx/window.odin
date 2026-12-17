// Minimal NSWindow + CAMetalLayer scaffolding for the spike. Deliberately crude — the parallel
// window/input spike worker owns the real findings on windowing; this only exists to display
// the Metal renderer. What matters here and carries over to the real port:
//   - layer-hosting a CAMetalLayer under the contentView (setLayer THEN setWantsLayer(true))
//   - contentsScale tracked from window backingScaleFactor, drawableSize in physical pixels
//   - render-on-demand: event loop blocks in nextEventMatchingMask, redraws only when dirty
package gfx_spike

import "base:runtime"
import "core:fmt"
import NS "vendor:darwin/AppKit"
import MTL "vendor:darwin/Metal"
import CA "vendor:darwin/QuartzCore"

WindowCtx :: struct {
	window:    ^NS.Window,
	view:      ^NS.View,
	layer:     ^CA.MetalLayer,
	delegate:  ^NS.WindowDelegate,
	running:   bool,
	dirty:     bool,
	// physical pixel size of the drawable last used for rendering
	width:     u32,
	height:    u32,
	scale:     f64,
}

ctx: WindowCtx

// Experiment hook: when > 0, the whole pipeline behaves as if backingScaleFactor were this value
// (testing whether a forced contentsScale gives high-res output in an unbundled binary).
forced_scale: f64

// Experiment: skip layer.colorspace entirely ("no colormatching occurs" per CAMetalLayer.h).
cs_nil: bool

effective_scale :: proc() -> f64 {
	return forced_scale if forced_scale > 0 else ctx.window->backingScaleFactor()
}

window_will_close :: proc(notification: ^NS.Notification) {
	ctx.running = false
}

window_did_resize :: proc(notification: ^NS.Notification) {
	ctx.dirty = true
}

window_did_backing_change :: proc(notification: ^NS.Notification) {
	ctx.dirty = true
}

// Creates the window at a size in POINTS. macOS windows always size in points; physical pixels
// come from multiplying by backingScaleFactor.
window_open :: proc(width, height: f64) -> bool {
	app := NS.Application.sharedApplication()
	app->setActivationPolicy(.Regular)

	delegate := NS.window_delegate_register_and_alloc({
		windowWillClose               = window_will_close,
		windowDidResize               = window_did_resize,
		windowDidChangeBackingProperties = window_did_backing_change,
	}, "FerroSpikeWindowDelegate", nil)
	if delegate == nil {
		fmt.eprintln("window: could not register delegate class")
		return false
	}
	ctx.delegate = delegate

	rect := NS.Rect{{100, 100}, {width, height}}
	style := NS.WindowStyleMask{.Titled, .Closable, .Miniaturizable, .Resizable}
	window := NS.Window.alloc()->initWithContentRect(rect, style, .Buffered, false)
	if window == nil {
		return false
	}
	ctx.window = window
	window->setTitle(NS.AT("ferro metal spike"))
	window->setDelegate(delegate)
	// No content view default behavior change needed; we layer-host a CAMetalLayer.

	ctx.view = window->contentView()
	layer := CA.MetalLayer.layer() // autoreleased; retained by the view once set
	ctx.layer = layer->retain()
	ctx.view->setLayer(layer)
	ctx.view->setWantsLayer(true)

	window->makeKeyAndOrderFront(nil)
	app->activateIgnoringOtherApps(true)
	ctx.running = true
	ctx.dirty = true
	ctx.scale = window->backingScaleFactor()
	return true
}

// The drawable size the renderer should use: view size in points * backing scale = physical pixels.
window_backing_size :: proc() -> (u32, u32, f64) {
	frame := ctx.view->frame()
	scale := effective_scale()
	return u32(frame.size.width * scale), u32(frame.size.height * scale), scale
}

// Pump one iteration of the event loop. Blocks up to `timeout` seconds waiting for events
// (render-on-demand). Returns false when the window closed.
window_pump :: proc(timeout: f64) -> bool {
	if !ctx.running {
		return false
	}
	NS.scoped_autoreleasepool()
	app := NS.Application.sharedApplication()
	deadline := NS.Date.dateWithTimeIntervalSinceNow(NS.TimeInterval(timeout))
	for {
		event := app->nextEventMatchingMask(~NS.EventMask{}, deadline, NS.DefaultRunLoopMode, true)
		if event == nil {
			break
		}
		app->sendEvent(event)
		deadline = nil // after the first event, drain without blocking
		if !ctx.running {
			return false
		}
	}
	app->updateWindows()
	// Track size/scale changes: resize feedback, backing-store moves between displays.
	w, h, scale := window_backing_size()
	if w != ctx.width || h != ctx.height || scale != ctx.scale {
		ctx.width, ctx.height, ctx.scale = w, h, scale
		ctx.layer->setContentsScale(scale)
		ctx.dirty = true
	}
	return ctx.running
}
