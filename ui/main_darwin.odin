package ferro_ui

// AppKit windowing: the window, its custom-chrome view, input translation, the manual runloop and the
// doorbell — the macOS twin of main_windows.odin. The architecture was validated end-to-end in
// spike/macos/integrated before this file existed:
//   * CAMetalLayer layer-hosting views NEVER receive drawRect, so the frame pump is entirely ours:
//     the runloop renders when app.dirty is set, and resize/backing notifications render inline
//     (they arrive even inside AppKit's nested resize-tracking loop, giving free live-resize repaints).
//   * there is no waitable wake handle on macOS: threads post an ApplicationDefined event (the doorbell,
//     coalesced by an atomic flag) because notifications and timers fire INSIDE the blocking
//     nextEventMatchingMask wait without returning control to the loop.
//   * input speaks ferro's neutral VK codes (Windows numeric values, keys.odin): letters/digits come
//     from charactersIgnoringModifiers (layout-translated, matching Windows VK semantics), navigation
//     keys from the ANSI keyCode table, and Command counts as Ctrl (Cmd+C is ferro's Ctrl+C).
// UI coordinates are physical pixels = view points * backingScaleFactor; ui.scale is that factor.

import "base:intrinsics"
import "base:runtime"
import "core:fmt"
import posix "core:sys/posix"
import "core:strings"
import "core:sync"
import "core:thread"
import "core:time"
import CG "core:sys/darwin/CoreGraphics"
import ObjC "core:sys/darwin/ObjectiveC"
import NS "vendor:darwin/AppKit"
import CA "vendor:darwin/QuartzCore"

darwin_window :: proc() -> ^NS.Window {
	return cast(^NS.Window)app.hwnd
}

main_view: ^NS.View
metal_layer: ^CA.MetalLayer
// Shown under the version in Settings.
PLATFORM_LABEL :: "macOS"

should_quit: bool
activation_retries: int // no closure capture in objc blocks: the retry counter is global state

// The doorbell: one coalesced ApplicationDefined event wakes the blocking nextEventMatchingMask wait.
// Threads (the FFI bridge, the control socket) never touch UI state directly; they only ring this.
wake_pending: u32

ring_doorbell :: proc() {
	old := sync.atomic_exchange(&wake_pending, 1)
	if old != 0 {
		return
	}
	event := NS.Event.otherEventWithType(
		.ApplicationDefined,
		CG.Point{0, 0},
		{},
		0,
		darwin_window()->windowNumber() if app.hwnd != nil else 0,
		nil,
		0, 0, 0,
	)
	if event == nil {
		return
	}
	NS.Application.sharedApplication()->postEvent(event, false)
}

gfx_target :: proc() -> rawptr {
	return rawptr(metal_layer)
}

window_visible :: proc() -> bool {
	if app.hwnd == nil {return false}
	window := darwin_window()
	if (u64(window->occlusionState()) & 2) == 0 {return false}
	if window->isMiniaturized() {return false}
	return true
}

// Sizes the Metal drawable to the view's backing size; the frame then draws in physical pixels.
// The dirty flag is always consumed, even when occluded: otherwise continuous animations spin
// the loop at full tilt rendering nothing (CAMetalLayer returns nil drawables and costs a frame
// of CPU each time). Continuous rendering while visible self-paces through drawable starvation.
render_frame :: proc() {
	if main_view == nil {
		return
	}
	bounds := main_view->bounds()
	scale := f32(darwin_window()->backingScaleFactor())
	wpx := u32(bounds.size.width * f64(scale) + 0.5)
	hpx := u32(bounds.size.height * f64(scale) + 0.5)
	if scale != ui.scale && scale > 0 {
		// Moved to a display with a different backing factor: the WM_DPICHANGED equivalent.
		ui.scale = scale
		rebake_fonts()
		icons_reset()
		thumbs_reset()
		skin_art_reset()
	}
	metal_layer->setContentsScale(f64(scale))
	gfx_resize(&app.gfx, wpx, hpx)
	frame()
}

// The cursor rect covers the whole view and follows ui.cursor; recomputed after every frame
// because invalidateCursorRectsForView is cheap and widgets set ui.cursor as they draw.
mac_cursor :: proc() -> ^NS.Cursor {
	switch ui.cursor {
	case .Hand: return NS.Cursor.pointingHandCursor()
	case .Text: return NS.Cursor.IBeamCursor()
	case .Arrow:
	}
	return NS.Cursor.arrowCursor()
}

invalidate_cursor :: proc() {
	if app.hwnd != nil && main_view != nil {
		darwin_window()->invalidateCursorRectsForView(main_view)
	}
}

// ---------------------------------------------------------------------------------------------------------------
// Input translation

// macOS hardware keyCodes for navigation keys; letters and digits come from charactersIgnoringModifiers
// instead (layout-translated, which is exactly what Windows VK codes mean).
mac_keycode_to_vk :: proc(keycode: u16) -> u32 {
	switch keycode {
	case 0x33: return VK_BACK    // delete (backspace)
	case 0x30: return VK_TAB
	case 0x24: return VK_RETURN  // return
	case 0x35: return VK_ESCAPE
	case 0x31: return VK_SPACE
	case 0x7B: return VK_LEFT
	case 0x7D: return VK_DOWN
	case 0x7C: return VK_RIGHT
	case 0x7E: return VK_UP
	case 0x7A: return VK_F5
	}
	return 0
}

// The VK for one key event: layout-translated letters (uppercased ASCII) and digits first, then the
// hardware keyCode table — so Ctrl+D is VK 'D' even on a non-QWERTY layout, like on Windows.
mac_event_vk :: proc(event: ^NS.Event) -> u32 {
	if chars := event->charactersIgnoringModifiers(); chars != nil {
		s := chars->odinString()
		if len(s) == 1 {
			c := s[0]
			if c >= 'a' && c <= 'z' {return u32(c) - 'a' + 'A'}
			if c >= 'A' && c <= 'Z' {return u32(c)}
			if c >= '0' && c <= '9' {return u32(c)}
		}
	}
	return mac_keycode_to_vk(event->keyCode())
}

// Pointer position in UI pixels: view points (the view is flipped, so y is already top-down) times
// the backing scale factor.
mac_mouse_pos :: proc(event: ^NS.Event) -> [2]f32 {
	p := main_view->convertPoint_fromView(event->locationInWindow(), nil)
	scale := f32(darwin_window()->backingScaleFactor())
	return {f32(p.x) * scale, f32(p.y) * scale}
}

// The top bar doubles as the title bar: points inside it that hit no widget drag the window.
// Everything is compared in UI pixels because app.chrome_hot rects are recorded in frame coordinates.
in_drag_region :: proc(p: [2]f32) -> bool {
	if app.game_mode || p.y >= app.topbar_h {
		return false
	}
	for r in app.chrome_hot {
		if contains(r, p) {
			return false
		}
	}
	return true
}

view_class :: proc() -> ObjC.Class {
	if cls := ObjC.objc_lookUpClass("FerroUIView"); cls != nil {
		return cls
	}
	cls := ObjC.objc_allocateClassPair(intrinsics.objc_find_class("NSView"), "FerroUIView", 0)

	imp_is_flipped :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool {
		return true
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("isFlipped"), auto_cast imp_is_flipped, "B@:")

	imp_accepts_first :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool {
		return true
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("acceptsFirstResponder"), auto_cast imp_accepts_first, "B@:")

	// One cursor rect over the whole view; the cursor itself follows ui.cursor.
	imp_reset_cursor :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) {
		context = runtime.default_context()
		view := cast(^NS.View)self
		view->addCursorRect(NS.Rect{}, mac_cursor())
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("resetCursorRects"), auto_cast imp_reset_cursor, "v@:")

	imp_update_tracking :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) {
		context = runtime.default_context()
		view := cast(^NS.View)self
		areas := view->trackingAreas()
		count := areas->count()
		for i in 0 ..< count {
			view->removeTrackingArea(cast(^NS.TrackingArea)areas->objectAtIndex(i))
		}
		area := NS.TrackingArea.alloc()->initWithRect(
			NS.Rect{},
			{.MouseEnteredAndExited, .MouseMoved, .ActiveInKeyWindow, .InVisibleRect, .EnabledDuringMouseDrag},
			view,
			nil,
		)
		view->addTrackingArea(area)
		area->release()
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("updateTrackingAreas"), auto_cast imp_update_tracking, "v@:")

	// Backing-scale changes (moving between 1x/2x displays): render inline, like resize.
	imp_backing_changed :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) {
		context = runtime.default_context()
		if window_visible() {
			render_frame()
		}
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("viewDidChangeBackingProperties"), auto_cast imp_backing_changed, "v@:")

	// ---- mouse ----
	imp_mouse_down :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		p := mac_mouse_pos(event)
		ui.mouse = p
		ui.focus_visible = false
		if in_drag_region(p) {
			// The macOS HTCAPTION: asynchronous, so our runloop is never starved.
			(cast(^NS.View)self)->window()->performWindowDragWithEvent(event)
			app.dirty = true
			return
		}
		ui.mouse_down, ui.mouse_pressed = true, true
		ui.double = event->clickCount() >= 2
		app.dirty = true
	}
	imp_mouse_up :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		ui.mouse = mac_mouse_pos(event)
		ui.mouse_down, ui.mouse_released = false, true
		app.dirty = true
	}
	imp_mouse_dragged :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		ui.mouse = mac_mouse_pos(event)
		app.dirty = true
	}
	imp_mouse_moved :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		ui.mouse = mac_mouse_pos(event)
		app.dirty = true
	}
	imp_mouse_exited :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		if !ui.mouse_down {
			ui.mouse = {-1e6, -1e6}
		}
		app.dirty = true
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseDown:"), auto_cast imp_mouse_down, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseUp:"), auto_cast imp_mouse_up, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseDragged:"), auto_cast imp_mouse_dragged, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseMoved:"), auto_cast imp_mouse_moved, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseExited:"), auto_cast imp_mouse_exited, "v@:@")

	// ---- scroll: fractional trackpad deltas are points (one line of scroll = 60 px on Windows),
	// mouse wheels report whole lines. Signs are normalized to the non-natural direction so
	// positive always scrolls toward the beginning, matching the Windows wheel convention.
	imp_scroll :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		dy := event->scrollingDeltaY()
		if event->isDirectionInvertedFromDevice() {
			dy = -dy
		}
		if event->hasPreciseScrollingDeltas() {
			ui.wheel += f32(dy) / 60
		} else {
			ui.wheel += f32(dy)
		}
		app.dirty = true
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("scrollWheel:"), auto_cast imp_scroll, "v@:@")

	// ---- keyboard ----
	imp_key_down :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		mods := event->modifierFlags()
		// modifierFlags is authoritative at this instant; keep the tracked state in step.
		ui.ctrl_down = .Command in mods || .Control in mods
		ui.shift_down = .Shift in mods
		vk := mac_event_vk(event)
		if vk != 0 {
			// Ctrl+Alt+A (Cmd/Control + Option) always gets back to the built-in theme, whatever
			// a custom theme did — the Ctrl+Alt+A of the Windows WM_SYSKEYDOWN path.
			if vk == 'A' && ui.ctrl_down && .Option in mods {
				choose_theme(DEFAULT_THEME_ID)
				app.dirty = true
				return
			}
			keyboard_key(vk, true)
		}
		// Text input mirrors WM_CHAR: no control chords, no control characters, no private-use
		// area glyphs (arrows and function keys). Backspace arrives as 0x7f on macOS but fields
		// expect Windows' \b; return is \r on both.
		if !ui.ctrl_down {
			if event->keyCode() == 0x33 {
				append(&ui.typed, '\b')
				app.dirty = true
				return
			}
			if chars := event->characters(); chars != nil {
				s := chars->odinString()
				for r in s {
					if r >= 32 && r != 0x7f && (r < 0xE000 || r > 0xF8FF) {
						append(&ui.typed, r)
					}
				}
				app.dirty = true
			}
		}
	}
	imp_key_up :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		// Non-modifier key-ups are ignored inside keyboard_key, so the vk barely matters.
		if vk := mac_event_vk(event); vk != 0 {
			keyboard_key(vk, false)
		}
	}
	imp_flags :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		mods := event->modifierFlags()
		ctrl := .Command in mods || .Control in mods
		shift := .Shift in mods
		if ctrl != ui.ctrl_down {keyboard_key(VK_CONTROL, ctrl)}
		if shift != ui.shift_down {keyboard_key(VK_SHIFT, shift)}
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("keyDown:"), auto_cast imp_key_down, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("keyUp:"), auto_cast imp_key_up, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("flagsChanged:"), auto_cast imp_flags, "v@:@")

	// ---- file drop (NSDraggingDestination) ----
	imp_dragging_entered :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, sender: ObjC.id) -> NS.DragOperation {
		return NS.DragOperation{.Copy}
	}
	imp_perform_drag :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, sender: ObjC.id) -> bool {
		context = runtime.default_context()
		return perform_file_drop(sender)
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("draggingEntered:"), auto_cast imp_dragging_entered, "Q@:@") // NSUInteger DragOperation
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("performDragOperation:"), auto_cast imp_perform_drag, "B@:@")

	ObjC.objc_registerClassPair(cls)
	return cls
}

// Hidden traffic lights make the stock NSWindow refuse key/main status, and non-key windows
// don't deliver mouse events — the subclass re-allows both.
window_class :: proc() -> ObjC.Class {
	if cls := ObjC.objc_lookUpClass("FerroUIWindow"); cls != nil {
		return cls
	}
	cls := ObjC.objc_allocateClassPair(intrinsics.objc_find_class("NSWindow"), "FerroUIWindow", 0)
	imp_key :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool {
		return true
	}
	imp_main :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool {
		return true
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("canBecomeKeyWindow"), auto_cast imp_key, "B@:")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("canBecomeMainWindow"), auto_cast imp_main, "B@:")
	ObjC.objc_registerClassPair(cls)
	return cls
}

main :: proc() {
	// SIGPIPE must never terminate the process: the control socket is a session protocol, and a
	// client that disconnects before reading a reply would otherwise kill the whole launcher on
	// the server's next write (unix sockets raise SIGPIPE; Windows named pipes just fail the write,
	// which the shared code already handles). The Rust runtime ignores SIGPIPE for the same reason
	// in every Rust program, but ferro-ui is an Odin executable loading the core as a library, so
	// nothing else covers it. Ignoring it turns the write into a plain EPIPE error instead.
	posix.sigignore(.SIGPIPE)
	update_probe()
	perf_init()
	perf_event("main")
	pool := NS.AutoreleasePool.alloc()->init()

	nsapp := NS.Application.sharedApplication()
	nsapp->setActivationPolicy(.Regular)

	delegate := NS.application_delegate_register_and_alloc(
		{
			applicationShouldTerminate = proc(sender: ^NS.Application) -> NS.ApplicationTerminateReply {
				// External quit requests (Dock menu, AppleScript quit, Cmd+Q forwarded by the system)
				// take the same clean exit path as the menu's Quit and the window close button: the
				// runloop epilogue closes the core and unlinks the control socket. Cancel + drive the
				// loop exit rather than terminate:'s synchronous exit(), which would strand the socket.
				request_quit()
				return .Cancel
			},
			applicationWillTerminate = proc(notification: ^NS.Notification) {
				// Belt and braces: a hard terminate: that ignores the Cancel still cleans up first.
				core_close(&app.core)
				control_stop()
			},
			applicationShouldHandleReopenHasVisibleWindows = proc(sender: ^NS.Application, has_visible: bool) -> bool {
				// Dock click with the window hidden (game mode): restore the launcher.
				if !has_visible {
					if app.game_mode {
						leave_game_mode()
					} else if app.hwnd != nil {
						darwin_window()->makeKeyAndOrderFront(nil)
					}
				}
				return true
			},
		},
		"FerroAppDelegate",
		nil,
	)
	if delegate != nil {
		nsapp->setDelegate(cast(^NS.ApplicationDelegate)delegate)
	}

	style := NS.WindowStyleMask{.Titled, .Closable, .Miniaturizable, .Resizable, .FullSizeContentView}
	wobj := ObjC.class_createInstance(window_class(), 0)
	window := (cast(^NS.Window)wobj)->initWithContentRect(
		NS.Rect{{100, 100}, {1200, 800}},
		style,
		.Buffered,
		false,
	)
	window->setTitle(NS.AT("ferro"))
	window->setTitlebarAppearsTransparent(true)
	window->setTitleVisibility(.Hidden)
	window->setMinSize(NS.Size{900, 620})
	window->setAcceptsMouseMovedEvents(true)
	app.hwnd = rawptr(window)
	perf_event("window_created")

	// ferro draws its own window buttons; the system traffic lights stay hidden.
	buttons := [?]NS.WindowButton{.CloseButton, .MiniaturizeButton, .ZoomButton}
	for b in buttons {
		btn := window->standardWindowButton(b)
		if btn != nil {btn->setHidden(true)}
	}

	cls := view_class()
	obj := ObjC.class_createInstance(cls, 0)
	view := (cast(^NS.View)obj)->initWithFrame(NS.Rect{{0, 0}, {1200, 800}})
	window->setContentView(view)
	main_view = view
	// Layer-hosting order matters: setLayer first, then setWantsLayer. Both the layer and the
	// device follow the autorelease rules of their creation methods, so both are retained.
	layer := CA.MetalLayer.layer()
	metal_layer = layer->retain()
	view->setLayer(layer)
	view->setWantsLayer(true)
	window->makeFirstResponder(view)

	// File drops: the legacy filenames pasteboard type, read back in perform_file_drop.
	types := NS.Array.arrayWithObject(cast(ObjC.id)NS.AT("NSFilenamesPboardType"))
	view->registerForDraggedTypes(types)

	// The menu bar needs the window to exist: the Window menu's items target it directly.
	menu_install()

	control_start()

	if !gfx_init(&app.gfx, gfx_target()) {
		fmt.eprintln("Metal initialisation failed.")
		return
	}
	perf_event("gfx_ready")
	app.motion = motion_allowed()
	app.theme = default_theme()
	replace(&app.theme_file, DEFAULT_THEME_ID)
	ui.scale = f32(window->backingScaleFactor())
	ui.clip = NO_CLIP_RECT
	rebake_fonts()
	perf_event("fonts_ready")
	icons_reset()
	thumbs_reset()
	skin_art_reset()
	apply_title_bar()
	update_handoff_load()

	app.export_configs = true
	app.export_local = true
	if err, ok := core_open(&app.core); ok {
		refresh_all()
		core_wake_start()
	} else {
		app.core_error = err
	}
	perf_event("core_started")
	if app.core.api.version != nil {
		replace(&app.version, strings.clone_from_cstring(app.core.api.version()))
	}

	wdelegate := NS.window_delegate_register_and_alloc(
		{
			windowWillClose = proc(notification: ^NS.Notification) {
				// Closing ferro's only window quits the launcher — the Windows close semantics:
				// no confirmation even while a game runs (the game is its own process and keeps
				// running; the Settings page's "When the game starts" help says as much).
				request_quit()
			},
			windowDidResize = proc(notification: ^NS.Notification) {
				// The WM_SIZE equivalent: render inline. Notifications arrive on the main thread
				// even inside AppKit's nested resize-tracking loop, so live resize repaints
				// for free — the validated answer to the missing drawRect.
				if window_visible() {
					render_frame()
				}
			},
			windowDidDeminiaturize = proc(notification: ^NS.Notification) {
				app.dirty = true
				ring_doorbell()
			},
			windowDidChangeOcclusionState = proc(notification: ^NS.Notification) {
				// Becoming visible again needs a repaint; the doorbell is required because
				// notifications fire inside the blocking wait without returning control.
				if (u64(darwin_window()->occlusionState()) & 2) != 0 {
					app.dirty = true
					ring_doorbell()
				}
			},
			windowDidResignKey = proc(notification: ^NS.Notification) {
				// Focus loss means key-ups may never arrive; don't let stale modifiers
				// reinterpret the next keys.
				keyboard_focus_lost()
			},
		},
		"FerroWindowDelegate",
		nil,
	)
	window->setDelegate(wdelegate)

	// The update handoff restores the frame after everything is sized.
	nsapp->finishLaunching()
	window->makeKeyAndOrderFront(nil)
	nsapp->activate()
	nsapp->activateIgnoringOtherApps(true)

	// Bare binaries activate late; retry until the window is key. Bundled apps activate on the
	// first or second pass, but a bare binary (a plain `odin build` run) never becomes active at
	// all — the retry is capped so it doesn't wake the process four times a second forever.
	NS.Timer.scheduledTimerWithTimeInterval_repeats_block(0.25, true, intrinsics.objc_block(
		proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			nsappx := NS.Application.sharedApplication()
			activation_retries += 1
			if !nsappx->isActive() && activation_retries < 12 {
				nsappx->activate()
				nsappx->activateIgnoringOtherApps(true)
				darwin_window()->makeKeyAndOrderFront(nil)
			} else {
				timer->invalidate()
			}
		},
	))

	app.dirty = true
	// Idle costs nothing: the loop sleeps in nextEventMatchingMask until input, the doorbell or a
	// timer deadline. This is the MsgWaitForMultipleObjects shape of the Windows loop, with one
	// addition: notifications and timers fire INSIDE the wait, so anything they dirty must ring
	// the doorbell to get control back.
	for !should_quit {
		inner_pool := NS.AutoreleasePool.alloc()->init()

		// Drain every pending event first, like the Windows PeekMessage loop.
		for {
			event := nsapp->nextEventMatchingMask(NS.EventMaskAny, NS.Date.distantPast(), NS.DefaultRunLoopMode, true)
			if event == nil {
				break
			}
			if event->type() != .ApplicationDefined {
				nsapp->sendEvent(event)
			}
		}

		// Reset the doorbell latch after the drain, never before it. The latch only suppresses
		// duplicate posts while one is still queued, and every wake source also sets its own
		// atomic condition flag (control_wake, theme_changed_wake), checked below regardless of
		// how the iteration was entered — so losing the doorbell event itself costs nothing as
		// long as the latch is consistent. Two failure shapes are covered by this placement:
		//   * a doorbell consumed by a nested event loop (window drag, modal file panel) never
		//     reaches this drain: the latch must not stay set, or every later ring is suppressed
		//     and control requests stall until real input happens to wake the loop;
		//   * clearing the latch BEFORE the drain (the tempting fix for the above) inverts the
		//     race: a ring landing mid-drain posts an event the drain consumes, after which the
		//     latch is still set — so a second ring after the drain is suppressed while no
		//     doorbell remains queued, a lost wakeup. After the drain there is no such window:
		//     either a doorbell is still queued (it wakes the blocking wait below) or the latch
		//     is clear and the next ring posts one.
		sync.atomic_store(&wake_pending, 0)

		for event in core_poll(&app.core) {
			handle_event(event)
			app.dirty = true
		}

		// Control requests ride the doorbell; the flag avoids taking the mutex every iteration.
		if sync.atomic_load(&control_wake) != 0 {
			sync.atomic_store(&control_wake, 0)
			control_receive()
		}

		// The theme kqueue watch thread reports changes the same way; applying them is main-thread work.
		if sync.atomic_load(&theme_changed_wake) != 0 {
			sync.atomic_store(&theme_changed_wake, 0)
			theme_files_changed()
		}

		ui_timer_poll()

		if app.dirty && !app.game_mode {
			app.dirty = false
			render_frame()
			invalidate_cursor()
			free_all(context.temp_allocator)
			continue
		}
		free_all(context.temp_allocator)

		// Sleep until the next event or the nearest timer deadline.
		until: ^NS.Date
		if wait_ms, ok := ui_timer_soonest(); ok {
			until = NS.Date.dateWithTimeIntervalSinceNow(NS.TimeInterval(wait_ms / 1000))
		} else {
			until = NS.Date.distantFuture()
		}
		// Never block when quitting: the doorbell posted for the quit may already have been
		// consumed inside this iteration's drain (it is posted from within sendEvent when the
		// quit arrives as a key equivalent), and distantFuture would then sleep until some
		// unrelated event happens along — the 6-second quit delay. should_quit is only
		// re-evaluated at the loop top, so the wait must be skipped explicitly.
		if should_quit {
			inner_pool->drain()
			continue
		}
		event := nsapp->nextEventMatchingMask(NS.EventMaskAny, until, NS.DefaultRunLoopMode, true)
		if event != nil {
			if event->type() != .ApplicationDefined {
				nsapp->sendEvent(event)
			}
		}
		inner_pool->drain()
	}

	// The control endpoint is the UI's: it dies with the loop, so unlink it before the core's
	// shutdown. Host::drop waits up to 10 s (tokio shutdown_timeout) for unabortable blocking
	// tasks — with a game running, its exit watcher waits in waitpid until the timeout — and
	// leaving the socket file for those seconds would resurrect the stale-endpoint bug.
	control_stop()
	core_close(&app.core)
	pool->drain()
}
