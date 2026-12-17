// INTEGRATION PROOF: windowing (spike/macos/win) + Metal renderer (spike/macos/gfx) merged
// into one program with ferro's real architecture shape:
//
//   * custom chrome: FullSizeContentView + hidden traffic lights + NSWindow subclass
//     (canBecomeKeyWindow/canBecomeMainWindow) — demo3 recipe
//   * manual nextEventMatchingMask runloop, per-iteration autorelease pools — demo1/5
//   * ApplicationDefined doorbell, coalesced with an atomic flag — demo4/5
//   * frame pump: state changes -> setNeedsDisplay -> updateWindows -> ONE drawRect — demo5
//   * CAMetalLayer layer-hosting + Metal instanced-quad renderer — spike/macos/gfx
//   * input: flipped coords, tracking areas, fractional scroll, Cmd->Ctrl translation — demo2
//
// THE SEAM QUESTION this program answers (both phase0 reports left it open):
//   does drawRect even fire for a layer-hosting CAMetalLayer view, and if it does, is
//   rendering *inside* drawRect correct? Answer is validated numerically below and written
//   into spike/reports/phase1-ui-integration.md. Fallback if drawRect never fires: render
//   in the main loop after updateWindows (the pure gfx-spike model), losing free live-resize
//   repaints.
//
// Run:  odin build . -out:integrated -o:speed && ./integrated            (watch it)
//       ./integrated selftest 2>&1 | tee /tmp/integrated_log.txt         (scripted validation)
package integrated

import "base:intrinsics"
import "base:runtime"
import "core:fmt"
import "core:math"
import "core:os"
import "core:strings"
import "core:sync"
import "core:thread"
import "core:time"
import CF "core:sys/darwin/CoreFoundation"
import CG "core:sys/darwin/CoreGraphics"
import ObjC "core:sys/darwin/ObjectiveC"
import posix "core:sys/posix"
import NS "vendor:darwin/AppKit"
import CA "vendor:darwin/QuartzCore"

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
// Neutral key codes: Windows VK values, so shared UI code never imports a platform header.
// macOS keyCodes are translated to these in keyDown; this is the exact table the real port uses.
// ----------------------------------------------------------------------------------------------

VK_BACK :: u32(0x08)
VK_TAB :: u32(0x09)
VK_RETURN :: u32(0x0D)
VK_ESCAPE :: u32(0x1B)
VK_SPACE :: u32(0x20)
VK_LEFT :: u32(0x25)
VK_UP :: u32(0x26)
VK_RIGHT :: u32(0x27)
VK_DOWN :: u32(0x28)

// macOS hardware keyCodes -> neutral VK. Letters/digits don't need translation for the demo
// (text input uses characters()), only navigation keys do.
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
	}
	return 0
}

Key_Event :: struct {
	vk:    u32,
	char:  rune, // 0 = not a text key
	ctrl:  bool, // macOS .Command maps here — Cmd+C is ferro's Ctrl+C
	shift: bool,
}

// ----------------------------------------------------------------------------------------------
// Input state: the macOS twin of what ferro's wnd_proc maintains. Event handlers ONLY mutate
// this and mark dirty; frame() consumes it. That is the exact seam shape the real port uses.
// ----------------------------------------------------------------------------------------------

Input :: struct {
	mouse:     [2]f32, // flipped view coords (top-left origin), points
	down:      bool,
	pressed:   bool, // edge-triggered, consumed each frame
	released:  bool,
	clicks:    int,
	moved:     bool,
	scroll:    [2]f32, // accumulated fractional pixel deltas since last frame
	keys:      [dynamic]Key_Event,
	ctrl:      bool,
	shift:     bool,
}
input: Input

// ----------------------------------------------------------------------------------------------
// App state (stands in for ferro's `app`): what the scene draws.
// ----------------------------------------------------------------------------------------------

State :: struct {
	frames:        int,
	wakes:         int,
	core_events:   int,
	clicks:        int,
	last_click:    [2]f32,
	search:        strings.Builder,
	list_offset:   f32,
	list_key_steps: int,
	hover_button:  int, // -1 none, 0 min, 1 zoom, 2 close
	zoomed:        bool,
	search_focused: bool,
	skipped_occluded: int,
	resize_renders: int,
	unexpected_drawrects: int,
}
frame_dirty: bool
state: State

// ----------------------------------------------------------------------------------------------
// Fake core: mutex FIFO + atomic doorbell, copied from demo5.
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

wake_pending: u32

main_window: ^NS.Window
main_view: ^NS.View
metal_layer: ^CA.MetalLayer
gfx: Gfx
fonts: Fonts
fonts_ok: bool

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

// The frame pump is entirely ours: CAMetalLayer content is never composited by AppKit's
// display cycle, so setNeedsDisplay/updateWindows/drawRect play no role in this architecture.
// (Measured fact: a layer-hosting CAMetalLayer view receives ZERO drawRect calls ever — see
// the integration report.) The main loop renders when frame_dirty is set; resize/backing
// notifications render inline because they arrive even inside AppKit's nested resize loop.
mark_dirty :: proc() {
	frame_dirty = true
}

// ----------------------------------------------------------------------------------------------
// ferro-dark palette (same values as the metal spike / ui/theme.odin).
// ----------------------------------------------------------------------------------------------

mixc :: proc(a, b: Color, t: f32) -> Color {
	return a + (b - a) * t
}
CANVAS :: Color{0.063, 0.067, 0.075, 1}
ACCENT :: Color{0.333, 0.502, 1.000, 1}
SURFACE :: Color{0.106, 0.110, 0.122, 1}
SURFACE_HOVER :: Color{0.145, 0.150, 0.165, 1}
BORDER :: Color{0.20, 0.21, 0.23, 1}
TEXT :: Color{0.92, 0.92, 0.94, 1}
TEXT_MUTED :: Color{0.58, 0.59, 0.63, 1}
CLOSE_RED :: Color{0.90, 0.30, 0.24, 1}

TOPBAR_H :: 52.0
WINBUTTON_W :: 46.0

fill :: proc(g: ^Gfx, x, y, w, h: f32, color: Color, radius: f32 = 0) {
	push_quad(g, Quad{rect = {x, y, w, h}, color = color, params = {radius, 0, 0, 0.5}})
}
outline_rect :: proc(g: ^Gfx, x, y, w, h: f32, color, border: Color, radius, bw: f32) {
	push_quad(g, Quad{rect = {x, y, w, h}, color = color, bcolor = border, params = {radius, bw, 0, 0.5}})
}

// Window-button rects in flipped view coords, w/h in points.
window_button_rect :: proc(i: int, w: f32) -> (x, y, bw, bh: f32) {
	return w - WINBUTTON_W * f32(3 - i), 0, WINBUTTON_W, TOPBAR_H
}

// ----------------------------------------------------------------------------------------------
// The scene: a ferro-frame miniature. Everything is drawn in POINTS multiplied by the backing
// scale factor into physical pixels — the same model as ferro's ui.scale DPI multiplier.
// ----------------------------------------------------------------------------------------------

draw_scene :: proc(view_w, view_h, scale: f32) {
	g := &gfx
	S :: proc(v: f32, scale: f32) -> f32 { return v * scale }
	s := scale
	W, H := view_w * s, view_h * s
	tbar := TOPBAR_H * s

	// canvas
	fill(g, 0, 0, W, H, CANVAS)

	// --- top bar (custom chrome strip) ---
	fill(g, 0, 0, W, tbar, SURFACE)
	fill(g, 0, tbar - s, W, s, BORDER) // separator line
	// wordmark
	draw_text(g, &fonts, &fonts.title, "ferro", 16 * s, (tbar - fonts.title.height) / 2, TEXT)

	// nav items, centered (static — the spike doesn't implement pages)
	nav := [?]string{"Home", "Instances", "Browse", "Settings"}
	total: f32 = 0
	for n in nav {total += text_width(&fonts.body, n) + 36 * s}
	x := (W - total) / 2
	for n, i in nav {
		w := text_width(&fonts.body, n) + 36 * s
		item_h := 34 * s
		if i == 0 {
			fill(g, x, (tbar - item_h) / 2, w, item_h, SURFACE_HOVER, 8 * s)
		}
		color := TEXT if i == 0 else TEXT_MUTED
		draw_text(g, &fonts, &fonts.body, n, x + 18 * s, (tbar - fonts.body.height) / 2, color)
		x += w + 4 * s
	}

	// window buttons (min / zoom / close), ferro's own chrome, right side
	bw := WINBUTTON_W * s
	icons := [3]Demo_Icon{.Minimize, .Maximize, .Close}
	for i in 0 ..< 3 {
		bx := W - bw * f32(3 - i)
		if state.hover_button == i {
			c := CLOSE_RED if i == 2 else SURFACE_HOVER
			fill(g, bx, 0, bw, tbar, c)
		}
		color := Color{1, 1, 1, 1} if state.hover_button == 2 else TEXT_MUTED
		glyph(g, &fonts, icons[i], bx + bw / 2, tbar / 2, color, small = true)
	}

	// --- content ---
	pad := 24 * s
	cy := tbar + pad

	// search field mock: proves text input end-to-end
	sf_w := math.min(W - 2 * pad, 420 * s)
	search_text := strings.to_string(state.search)
	outline_rect(g, pad, cy, sf_w, 34 * s, SURFACE, ACCENT if state.search_focused else BORDER, 8 * s, s)
	label := search_text if len(search_text) > 0 else "Type to search — Cmd+C copy, arrows scroll"
	lcolor := TEXT if len(search_text) > 0 else TEXT_MUTED
	draw_text(g, &fonts, &fonts.body, label, pad + 12 * s, cy + (34 * s - fonts.body.height) / 2, lcolor)

	// a card with a launch button
	card := [4]f32{pad, cy + 52 * s, W - 2 * pad, 120 * s}
	fill(g, card.x, card.y, card.z, card.w, SURFACE, 10 * s)
	draw_text(g, &fonts, &fonts.strong, "Survival Plus", card.x + 16 * s, card.y + 14 * s, TEXT)
	draw_text(g, &fonts, &fonts.body, "Minecraft 1.21.4 · Fabric · 83 mods", card.x + 16 * s, card.y + 14 * s + fonts.strong.height + 6 * s, TEXT_MUTED)
	btn_w := 130 * s
	btn := [4]f32{card.x + card.z - btn_w - 16 * s, card.y + (card.w - 36 * s) / 2, btn_w, 36 * s}
	fill(g, btn.x, btn.y, btn.z, btn.w, ACCENT, 8 * s)
	play_size := fonts.body.height
	glyph(g, &fonts, .Play, btn.x + 22 * s, btn.y + btn.w / 2, Color{1, 1, 1, 1})
	draw_text(g, &fonts, &fonts.strong, "Launch", btn.x + 36 * s, btn.y + (btn.w - play_size) / 2, Color{1, 1, 1, 1})

	// scrollable list mock: rows clipped to a region, offset by fractional scroll input
	list := [4]f32{pad, card.y + card.w + 16 * s, W - 2 * pad, H - (card.y + card.w + 16 * s) - 56 * s}
	fill(g, list.x, list.y, list.z, list.w, SURFACE, 10 * s)
	g.clip = {list.x, list.y, list.x + list.z, list.y + list.w}
	row_h := 26 * s
	max_off := math.max(0, 40 * row_h - list.w)
	state.list_offset = clamp(state.list_offset, 0, max_off)
	for i in 0 ..< 40 {
		ry := list.y + 8 * s + f32(i) * row_h - state.list_offset
		if ry + row_h < list.y || ry > list.y + list.w {continue}
		text := fmt.tprintf("mod %02d — ferro scrolls fractionally on macOS", i + 1)
		draw_text(g, &fonts, &fonts.mono, text, list.x + 14 * s, ry + (row_h - fonts.mono.height) / 2, TEXT_MUTED)
	}
	g.clip = NO_CLIP

	// status bar: mono stats line proving live state updates
	stats := fmt.tprintf("frames %d  wakes %d  core %d  clicks %d  arrows %d  offset %.1f  resize %d  skipped %d",
		state.frames, state.wakes, state.core_events, state.clicks, state.list_key_steps, state.list_offset / s, state.resize_renders, state.skipped_occluded)
	draw_text(g, &fonts, &fonts.mono, stats, pad, H - pad - fonts.mono.height, TEXT_MUTED)
}

// ----------------------------------------------------------------------------------------------
// render() IS the frame — the exact twin of ferro's Windows frame body: consume input, lay out,
// draw the scene into quads, present. Called from the main loop (dirty model) and inline from
// resize/backing notifications (the WM_SIZE equivalent). One thread, no locking, like wnd_proc.
// ----------------------------------------------------------------------------------------------

window_visible :: proc() -> bool {
	if main_window == nil {return false}
	if (u64(main_window->occlusionState()) & 2) == 0 {return false}
	if main_window->isMiniaturized() {return false}
	return true
}

render :: proc(reason: string) -> bool {
	if !window_visible() {
		state.skipped_occluded += 1
		log("render skipped (%s): occluded or miniaturized", reason)
		return false
	}
	consume_input()
	bounds := main_view->bounds()
	scale := f32(main_window->backingScaleFactor())
	wpx := u32(math.round(bounds.size.width * f64(scale)))
	hpx := u32(math.round(bounds.size.height * f64(scale)))
	metal_layer->setContentsScale(f64(scale))
	gfx_resize(&gfx, wpx, hpx)
	draw_scene(f32(bounds.size.width), f32(bounds.size.height), scale)
	gfx_frame(&gfx, CANVAS)
	state.frames += 1
	frame_dirty = false
	log("frame #%d (reason: %s, %.0fx%.0fpt @%.1fx)", state.frames, reason, bounds.size.width, bounds.size.height, scale)
	return true
}

consume_input :: proc() {
	// clicks in content
	if input.pressed {
		state.clicks += 1
		state.last_click = input.mouse
	}
	// scroll
	if input.scroll.y != 0 || input.scroll.x != 0 {
		scale := main_window->backingScaleFactor()
		state.list_offset += -input.scroll.y * f32(scale)
	}
	// keys
	for k in input.keys {
		if k.vk == VK_DOWN {
			state.list_offset += 26
			state.list_key_steps += 1
		} else if k.vk == VK_UP {
			state.list_offset -= 26
			state.list_key_steps += 1
		} else if k.vk == VK_BACK {
			if strings.builder_len(state.search) > 0 {
				strings.pop_rune(&state.search)
			}
		} else if k.char != 0 && !k.ctrl {
			strings.write_rune(&state.search, k.char)
			state.search_focused = true
		}
		if k.ctrl && k.char == 'c' {
			log("frame: Cmd+C seen as ctrl+c — translation correct")
		}
	}
	clear(&input.keys)
	input.pressed = false
	input.released = false
	input.scroll = 0
	input.moved = false
}

in_chrome_button :: proc(p: [2]f32, view_w: f32) -> int {
	if p.y >= TOPBAR_H {return -1}
	for i in 0 ..< 3 {
		x, y, bw, bh := window_button_rect(i, view_w)
		if p.x >= x && p.x < x + bw && p.y >= y && p.y < y + bh {
			return i
		}
	}
	return -1
}

view_class :: proc() -> ObjC.Class {
	if cls := ObjC.objc_lookUpClass("FerroIntegratedView"); cls != nil {
		return cls
	}
	cls := ObjC.objc_allocateClassPair(intrinsics.objc_find_class("NSView"), "FerroIntegratedView", 0)

	imp_is_flipped :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool {
		return true
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("isFlipped"), auto_cast imp_is_flipped, "B@:")

	imp_accepts_first :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) -> bool {
		return true
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("acceptsFirstResponder"), auto_cast imp_accepts_first, "B@:")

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

	// THE SEAM EXPERIMENT: drawRect is a canary. If it EVER fires for this layer-hosting
	// CAMetalLayer view, the log shows it — it means AppKit's display cycle is live for this
	// view type and the architecture would need to account for it. Expected: never.
	imp_draw_rect :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, dirty: NS.Rect) {
		context = runtime.default_context()
		state.unexpected_drawrects += 1
		log("UNEXPECTED drawRect #%d — layer-hosting views do get display-cycle calls!", state.unexpected_drawrects)
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("drawRect:"), auto_cast imp_draw_rect, "v@:{CGRect={CGPoint=dd}{CGSize=dd}}")

	// Backing-scale changes (moving between 1x/2x displays): re-render immediately, like resize.
	imp_backing_changed :: proc "c" (self: ObjC.id, cmd: ObjC.SEL) {
		context = runtime.default_context()
		if render("viewDidChangeBackingProperties") {state.resize_renders += 1}
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("viewDidChangeBackingProperties"), auto_cast imp_backing_changed, "v@:")

	// ---- mouse ----
	update_pos :: proc "contextless" (self: ObjC.id, event: ^NS.Event) -> [2]f32 {
		p := (cast(^NS.View)self)->convertPoint_fromView(event->locationInWindow(), nil)
		return {f32(p.x), f32(p.y)}
	}

	imp_mouse_down :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		view := cast(^NS.View)self
		p := update_pos(self, event)
		input.mouse = p
		input.down = true
		input.pressed = true
		input.clicks = int(event->clickCount())

		bounds := view->bounds()
		if btn := in_chrome_button(p, f32(bounds.size.width)); btn >= 0 {
			win := view->window()
			switch btn {
			case 0:
				log("chrome: minimize")
				win->performMiniaturize(nil)
			case 1:
				log("chrome: zoom")
				win->performZoom(nil)
				state.zoomed = !state.zoomed
			case 2:
				log("chrome: close")
				win->performClose(nil)
			}
			input.pressed = false // chrome clicks don't reach content
			return
		}
		if p.y < TOPBAR_H {
			// drag region: the macOS HTCAPTION. Async — no modal starvation of our loop.
			log("chrome: performWindowDragWithEvent")
			view->window()->performWindowDragWithEvent(event)
			input.pressed = false
			return
		}
		mark_dirty()
	}
	imp_mouse_up :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		input.mouse = update_pos(self, event)
		input.down = false
		input.released = true
		mark_dirty()
	}
	imp_mouse_dragged :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		input.mouse = update_pos(self, event)
		input.moved = true
		mark_dirty()
	}
	imp_mouse_moved :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		view := cast(^NS.View)self
		p := update_pos(self, event)
		input.mouse = p
		input.moved = true
		hover := in_chrome_button(p, f32(view->bounds().size.width))
		if hover != state.hover_button {
			state.hover_button = hover
		}
		mark_dirty()
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseDown:"), auto_cast imp_mouse_down, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseUp:"), auto_cast imp_mouse_up, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseDragged:"), auto_cast imp_mouse_dragged, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("mouseMoved:"), auto_cast imp_mouse_moved, "v@:@")

	imp_scroll :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		precise := event->hasPreciseScrollingDeltas()
		dx, dy: f64
		if precise {
			// trackpad: already in points, fractional
			dx, dy = event->scrollingDeltaX(), event->scrollingDeltaY()
		} else {
			// mouse wheel: line units — scale like Windows' lines-per-notch
			dx, dy = event->scrollingDeltaX() * 24, event->scrollingDeltaY() * 24
		}
		input.scroll.x += f32(dx)
		input.scroll.y += f32(dy)
		log("scroll precise=%v delta=(%.3f,%.3f) accum=(%.2f,%.2f)", precise, dx, dy, input.scroll.x, input.scroll.y)
		mark_dirty()
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("scrollWheel:"), auto_cast imp_scroll, "v@:@")

	// ---- keyboard ----
	imp_key_down :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		mods := event->modifierFlags()
		ctrl := .Command in mods || .Control in mods // Cmd-for-Ctrl: the macOS port's central input mapping
		shift := .Shift in mods
		vk := mac_keycode_to_vk(event->keyCode())
		ch: rune
		if chars := event->characters(); chars != nil {
			s := chars->odinString()
			for r in s {ch = r; break}
		}
		// control keys produce control chars or private-use-area glyphs (arrows etc.) — not text
		if ch != 0 && (ch < 32 || ch == 0x7f || (ch >= 0xE000 && ch <= 0xF8FF)) {ch = 0}
		// keys with a navigation vk aren't text input either (except where both apply, like space)
		if vk != 0 && vk != VK_SPACE {ch = 0}
		if vk == 0 && ch == 0 {return}
		append(&input.keys, Key_Event{vk, ch, ctrl, shift})
		log("keyDown keyCode=0x%02x vk=0x%02x char=%q ctrl=%v (cmd=%v) repeat=%v",
			event->keyCode(), vk, ch, ctrl, .Command in mods, event->isARepeat())
		mark_dirty()
	}
	imp_key_up :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
	}
	imp_flags :: proc "c" (self: ObjC.id, cmd: ObjC.SEL, event: ^NS.Event) {
		context = runtime.default_context()
		mods := event->modifierFlags()
		input.ctrl = .Command in mods || .Control in mods
		input.shift = .Shift in mods
	}
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("keyDown:"), auto_cast imp_key_down, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("keyUp:"), auto_cast imp_key_up, "v@:@")
	ObjC.class_addMethod(cls, intrinsics.objc_find_selector("flagsChanged:"), auto_cast imp_flags, "v@:@")

	ObjC.objc_registerClassPair(cls)
	return cls
}

// ----------------------------------------------------------------------------------------------
// NSWindow subclass — required for custom chrome (phase0-windowing: hidden traffic lights make
// the stock NSWindow refuse key/main status, and non-key windows don't deliver mouse events).
// ----------------------------------------------------------------------------------------------

window_class :: proc() -> ObjC.Class {
	if cls := ObjC.objc_lookUpClass("FerroIntegratedWindow"); cls != nil {
		return cls
	}
	cls := ObjC.objc_allocateClassPair(intrinsics.objc_find_class("NSWindow"), "FerroIntegratedWindow", 0)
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

// ----------------------------------------------------------------------------------------------
// Scripted fake-core thread: burst + spaced events, then silence (idle CPU measurement window).
// ----------------------------------------------------------------------------------------------

core_thread_proc :: proc() {
	pool := NS.AutoreleasePool.alloc()->init()
	time.sleep(500 * time.Millisecond)
	log("core: pushing burst of 5")
	for i in 1 ..= 5 {
		core_push(fmt.aprintf("burst event %d/5", i, allocator = context.allocator))
		ring_doorbell()
	}
	time.sleep(1000 * time.Millisecond)
	for i in 1 ..= 3 {
		core_push(fmt.aprintf("spaced event %d/3", i, allocator = context.allocator))
		ring_doorbell()
		time.sleep(300 * time.Millisecond)
	}
	log("core: going silent")
	pool->drain()
}

// ----------------------------------------------------------------------------------------------
// Synthetic input helpers (demo2 recipe).
// ----------------------------------------------------------------------------------------------

post_mouse :: proc(type: NS.EventType, x, y: f64, clicks: NS.Integer) {
	wnum := main_window->windowNumber()
	// NSEvent mouse locations are window-FRAME-relative, bottom-left origin: convert from our
	// flipped top-left view coords. In a FullSizeContentView window the frame and content area
	// coincide, so this is a plain vertical flip.
	h := main_window->frame().size.height
	event := NS.Event.mouseEventWithType(type, CG.Point{x, h - y}, {}, 0, wnum, nil, 0, clicks, 1.0)
	NS.Application.sharedApplication()->postEvent(event, false)
}

post_key :: proc(down: bool, keycode: u16, mods: NS.EventModifierFlags, chars: string) {
	cs := NS.String.alloc()->initWithOdinString(chars)
	event := NS.Event.keyEventWithType(
		.KeyDown if down else .KeyUp,
		CG.Point{100, 100},
		mods,
		0,
		main_window->windowNumber(),
		nil,
		cs,
		cs,
		false,
		keycode,
	)
	cs->release()
	NS.Application.sharedApplication()->postEvent(event, false)
}

post_scroll_pixels :: proc(dy: i32) {
	// NOTE: CGEventPostToPid routing is silently blocked on this VM (phase0-windowing), so
	// the event is delivered directly to the view's scrollWheel: handler. Everything the
	// handler itself does — precise-delta detection, fractional accumulation — is the real
	// code path a physical trackpad/wheel would take after AppKit routing.
	cg := CG.EventCreateScrollWheelEvent(nil, .Pixel, 2, dy, 0)
	if cg == nil {log("scroll synth: EventCreateScrollWheelEvent nil"); return}
	event := NS.Event.eventWithCGEvent(cg)
	CF.Release(auto_cast cg)
	if event == nil {log("scroll synth: eventWithCGEvent nil"); return}
	main_view->scrollWheel(event)
}

// ----------------------------------------------------------------------------------------------
// Framebuffer capture: reuses the spike's blit-encoder dump — no screen permission needed.
// ----------------------------------------------------------------------------------------------

capture_png :: proc(path: string) {
	// re-draw the scene into the quad list and dump exactly what would present
	bounds := main_view->bounds()
	scale := f32(main_window->backingScaleFactor())
	draw_scene(f32(bounds.size.width), f32(bounds.size.height), scale)
	if gfx_frame_dump_png(&gfx, CANVAS, path) {
		log("capture: wrote %s (%dx%d px)", path, gfx.width, gfx.height)
	} else {
		log("capture: FAILED")
	}
}

// ----------------------------------------------------------------------------------------------

should_quit: bool
loop_iterations: int

main :: proc() {
	start_time = time.tick_now()
	pool := NS.AutoreleasePool.alloc()->init()

	selftest := false
	for arg in os.args[1:] {
		if arg == "selftest" {selftest = true}
	}

	app := NS.Application.sharedApplication()
	app->setActivationPolicy(.Regular)

	// fonts first: the scene needs them even for the first frame
	scale0: f32 = 1
	fonts, fonts_ok = fonts_bake(scale0)
	if !fonts_ok {
		log("FATAL: font bake failed")
		return
	}
	log("fonts baked: atlas %dpx", fonts.atlas_size)

	style := NS.WindowStyleMask{.Titled, .Closable, .Miniaturizable, .Resizable, .FullSizeContentView}
	wobj := ObjC.class_createInstance(window_class(), 0)
	window := (cast(^NS.Window)wobj)->initWithContentRect(
		NS.Rect{{100, 100}, {960, 640}},
		style,
		.Buffered,
		false,
	)
	window->setTitle(NS.AT("ferro integrated spike"))
	window->setTitlebarAppearsTransparent(true)
	window->setTitleVisibility(.Hidden)
	window->setMinSize(NS.Size{560, 400})
	window->setAcceptsMouseMovedEvents(true)
	main_window = window

	// hide the system traffic lights — ferro draws its own window controls
	buttons := [?]NS.WindowButton{.CloseButton, .MiniaturizeButton, .ZoomButton}
	for b in buttons {
		btn := window->standardWindowButton(b)
		if btn != nil {btn->setHidden(true)}
	}

	// content view: layer-hosting CAMetalLayer
	cls := view_class()
	obj := ObjC.class_createInstance(cls, 0)
	view := (cast(^NS.View)obj)->initWithFrame(NS.Rect{{0, 0}, {960, 640}})
	window->setContentView(view)
	main_view = view
	layer := CA.MetalLayer.layer()
	metal_layer = layer->retain()
	view->setLayer(layer)
	view->setWantsLayer(true)
	window->makeFirstResponder(view)

	if !gfx_init(&gfx, metal_layer) {
		log("FATAL: gfx_init failed")
		return
	}
	gfx_set_atlas(&gfx, fonts.pixels, u32(fonts.atlas_size), u32(fonts.atlas_size))
	log("metal initialized, atlas uploaded")

	wdelegate := NS.window_delegate_register_and_alloc(
		{
			windowWillClose = proc(notification: ^NS.Notification) {
				log("windowWillClose — quitting")
				should_quit = true
			},
			windowDidResize = proc(notification: ^NS.Notification) {
				// The WM_SIZE equivalent: render inline. Notifications are delivered on the
				// main thread even inside AppKit's nested resize-tracking loop, so live
				// resize repaints for free — no drawRect dependency, no batching concern.
				if render("windowDidResize") {state.resize_renders += 1}
			},
			windowDidMiniaturize = proc(notification: ^NS.Notification) {
				log("windowDidMiniaturize")
			},
			windowDidDeminiaturize = proc(notification: ^NS.Notification) {
				log("windowDidDeminiaturize")
				mark_dirty()
				ring_doorbell()
			},
			windowDidChangeOcclusionState = proc(notification: ^NS.Notification) {
				visible := (u64(main_window->occlusionState()) & 2) != 0
				log("occlusionState changed: visible=%v", visible)
				if visible {
					mark_dirty()
					ring_doorbell()
				}
			},
		},
		"IntegratedWindowDelegate",
		nil,
	)
	window->setDelegate(wdelegate)

	app->finishLaunching()
	window->makeKeyAndOrderFront(nil)
	app->activate()
	app->activateIgnoringOtherApps(true)

	// activation retry (bare binaries activate late) — demo3 recipe
	NS.Timer.scheduledTimerWithTimeInterval_repeats_block(0.25, true, intrinsics.objc_block(
		proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			appx := NS.Application.sharedApplication()
			if !appx->isActive() {
				appx->activate()
				appx->activateIgnoringOtherApps(true)
				main_window->makeKeyAndOrderFront(nil)
			} else {
				timer->invalidate()
			}
		},
	))

	thread.create_and_start(core_thread_proc)

	if selftest {
		// t=4.0: content click + mouse move
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(4.0, false, intrinsics.objc_block(proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			log("selftest: content click at (400,300)")
			post_mouse(.MouseMoved, 400, 300, 0)
			post_mouse(.LeftMouseDown, 400, 300, 1)
			post_mouse(.LeftMouseUp, 400, 300, 1)
		}))
		// t=4.5: keys — 'a', arrow down x3, Cmd+C, backspace
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(4.5, false, intrinsics.objc_block(proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			log("selftest: keys")
			post_key(true, 0x00, {}, "a") // 'a'
			post_key(false, 0x00, {}, "a")
			for i in 0 ..< 3 {
				post_key(true, 0x7D, {}, "") // down arrow
				post_key(false, 0x7D, {}, "")
			}
			post_key(true, 0x08, {.Command}, "c") // Cmd+C
			post_key(false, 0x08, {.Command}, "c")
			post_key(true, 0x33, {}, "\x7f") // backspace
			post_key(false, 0x33, {}, "\x7f")
		}))
		// t=5.2: fractional scroll via CGEventPostToPid
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(5.2, false, intrinsics.objc_block(proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			log("selftest: scroll events")
			post_scroll_pixels(-7)
			post_scroll_pixels(-13)
			post_scroll_pixels(21)
		}))
		// t=6.0: programmatic resize probe, 15 steps
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(6.0, false, intrinsics.objc_block(proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			log("selftest: resize probe start (frames=%d)", state.frames)
			f := main_window->frame()
			for i in 0 ..< 15 {
				w := f.size.width + f64(i) * 4
				h := f.size.height + f64(i) * 2
				main_window->setFrame_display(NS.Rect{f.origin, {w, h}}, true)
				ev := NS.Application.sharedApplication()->nextEventMatchingMask(NS.EventMaskAny, nil, NS.DefaultRunLoopMode, true)
				if ev != nil {NS.Application.sharedApplication()->sendEvent(ev)}
			}
			log("selftest: resize probe end (frames=%d)", state.frames)
		}))
		// t=7.5: miniaturize; t=8.2 core event while miniaturized; t=9.2 restore
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(7.5, false, intrinsics.objc_block(proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			log("selftest: miniaturize")
			main_window->miniaturize(nil)
		}))
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(8.2, false, intrinsics.objc_block(proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			log("selftest: core event while miniaturized")
			core_push(fmt.aprintf("event while miniaturized", allocator = context.allocator))
			ring_doorbell()
		}))
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(9.2, false, intrinsics.objc_block(proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			log("selftest: deminiaturize")
			main_window->deminiaturize(nil)
		}))
		// t=10.2: capture framebuffer + stats
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(10.2, false, intrinsics.objc_block(proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			capture_png("/tmp/integrated_frame.png")
			log("STATS iterations=%d wakes=%d frames=%d resize_renders=%d skipped=%d clicks=%d unexpected_drawrects=%d",
				loop_iterations, state.wakes, state.frames, state.resize_renders, state.skipped_occluded, state.clicks, state.unexpected_drawrects)
		}))
		// t=10.8: click the close chrome button -> validates chrome close AND exits cleanly
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(10.8, false, intrinsics.objc_block(proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			w := f32(main_window->frame().size.width)
			x, y, bw, bh := window_button_rect(2, w)
			log("selftest: clicking close button at (%.0f,%.0f)", x + bw / 2, y + bh / 2)
			post_mouse(.MouseMoved, f64(x + bw / 2), f64(y + bh / 2), 0)
			post_mouse(.LeftMouseDown, f64(x + bw / 2), f64(y + bh / 2), 1)
			post_mouse(.LeftMouseUp, f64(x + bw / 2), f64(y + bh / 2), 1)
		}))
		// backup quit
		NS.Timer.scheduledTimerWithTimeInterval_repeats_block(13.0, false, intrinsics.objc_block(proc "c" (timer: ^NS.Timer) {
			context = runtime.default_context()
			log("backup quit: close click may have failed")
			should_quit = true
			ring_doorbell()
		}))
	}

	frame_dirty = true
	log("entering manual runloop")
	for !should_quit {
		inner_pool := NS.AutoreleasePool.alloc()->init()
		loop_iterations += 1

		event := app->nextEventMatchingMask(NS.EventMaskAny, NS.Date.distantFuture(), NS.DefaultRunLoopMode, true)
		if event != nil {
			if event->type() == .ApplicationDefined {
				state.wakes += 1
				sync.atomic_store(&wake_pending, 0)
				log("WAKE #%d (doorbell consumed)", state.wakes)
			} else {
				app->sendEvent(event)
			}
		}

		drained := core_drain()
		for item in drained {
			state.core_events += 1
			log("  drained: %s", item)
			delete(item)
		}
		if len(drained) > 0 {
			mark_dirty()
		}

		// The frame pump: exactly one render per dirty iteration. Nothing dirty -> no GPU
		// work, no frame, no CPU. This replaces BOTH updateWindows/drawRect (inert for
		// layer-hosting views) and ferro's Windows dirty-flag render after message dispatch.
		if frame_dirty {
			render("dirty")
		}

		free_all(context.temp_allocator)
		inner_pool->drain()
	}

	log("shutdown: %d iterations, %d wakes, %d frames, %d unexpected drawRects", loop_iterations, state.wakes, state.frames, state.unexpected_drawrects)
	pool->drain()
}
