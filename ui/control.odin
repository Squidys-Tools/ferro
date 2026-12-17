package ferro_ui

// Programmatic control. Anything a person can do in the window is also an API: ferro-ui serves a local
// socket (named pipe on Windows, unix domain socket on macOS; the transports are control_windows.odin and
// control_darwin.odin) and `ferro ui` is the client. Each request is one JSON line and gets
// one JSON reply line:
//   {"op":"widgets"}                         every interactive widget on screen: name, rect, layer, state
//   {"op":"state"}                           page, tab, dialog, menu, selected instance, toasts, running operation
//   {"op":"click","name":"button:Launch"}    activate a widget ("double":true for a double-click)
//   {"op":"focus","name":"field:Search instances"}
//   {"op":"type","text":"hello"}             text for the focused field, like WM_CHAR
//   {"op":"key","key":"tab","ctrl":false,"shift":false}
//   {"op":"wheel","text":"-3"}               wheel notches (positive = up) with the pointer over the widget
//                                            in "name", or the window centre when omitted
//   {"op":"hover","name":"inst:a"}           move the pointer over a widget (centre) without clicking
//   {"op":"capture","text":"<path>"}         write the framebuffer as a PNG (macOS only)
//   {"op":"menu","name":"quit"}              run a platform menu action (macOS menu bar; see menu_darwin.odin)
//   {"op":"oskey","key":"q","ctrl":true}     synthesize a real OS key event (macOS only) — the platform
//                                            dispatch pipeline decides what handles it, so menu key
//                                            equivalents (Cmd+Q etc.) are testable end to end
// Clicks and keys go through the same `interact` and keyboard paths as real input, so a widget covered by a dialog
// is exactly as unreachable as it is for a person, and no pixel coordinates are involved.
//
// Ordering notes (validated in spike/reports/phase3-macos-polish.md): requests are strictly serialized —
// the reply to one request goes out before the next request line is read, and `control_answer` resets the
// stage machine to Idle, so a lookup can never land between a click's activation and its answer. A click is
// answered mid-frame the moment `interact` hands it to the widget (so a click that opens a modal system
// dialog cannot deadlock the client), but any follow-up request still sees the click's effect because its
// lookup runs against the first frame rendered after it arrives, which is always a post-click frame: the
// click itself sets ui.clicked, keeping the frame pump going. State that only arrives asynchronously from
// the core (installs, launches, version lists) is inherently later than any reply; tests must poll `state`
// for it rather than sleep a fixed time.

import "core:encoding/json"
import "core:fmt"
import "core:strconv"
import "core:strings"
import "core:sync"

Control_Item :: struct {
	wid:        u64,
	name:       string, // the widget's id label, e.g. "button:Launch"; valid for the current frame
	r, clip:    Rect,
	layer:      int,
	enabled:    bool, // false when an open dialog or menu blocks it
	scroll_key: u64,
}

Control_Stage :: enum {
	Idle,
	Lookup, // the request runs at the end of the next frame, against what that frame drew
	Activate, // a click was handed to `interact`; the reply waits until the frame that drew the widget again
	Settle, // keys or text were queued; the reply waits until a frame consumed them
}

Control_Request :: struct {
	op, name, text, key: string,
	double, ctrl, shift: bool,
}

Control :: struct {
	// shared with the pipe thread
	lock:     sync.Mutex,
	incoming: string, // request line, owned by the UI thread once taken
	reply:    string, // reply line, owned by the pipe thread once posted
	answered: sync.Sema,
	// UI thread only
	stage:    Control_Stage,
	req:      Control_Request,
	raw:      string,
	items:    [dynamic]Control_Item,
	click:    u64,
	// Frames the current stage has waited. Activate uses it to tolerate a click target missing one frame
	// (scrolled or mid-layout when the lookup ran) without wedging the pipe when it vanished for good;
	// Settle uses it for a capture that hasn't been consumed yet because no drawable was available.
	wait_age: int,
	doubled:  bool, // a --double click set ui.double, which ends with its frame
}

control: Control

// Hands one request to the UI thread and waits for its reply.
control_call :: proc(line: string) -> string {
	sync.mutex_lock(&control.lock)
	control.incoming = strings.clone(line)
	sync.mutex_unlock(&control.lock)
	control_notify()
	sync.sema_wait(&control.answered)
	sync.mutex_lock(&control.lock)
	defer sync.mutex_unlock(&control.lock)
	reply := control.reply
	control.reply = ""
	return reply
}

// UI thread, from CONTROL_MESSAGE.
control_receive :: proc() {
	sync.mutex_lock(&control.lock)
	raw := control.incoming
	control.incoming = ""
	sync.mutex_unlock(&control.lock)
	if raw == "" {
		return
	}
	control.raw = raw
	if json.unmarshal_string(raw, &control.req) != nil {
		control_fail("request is not valid JSON")
		return
	}
	// Menu actions and OS-level key events are platform seams, not widget interactions: they need no
	// frame and stay available while the window is hidden in game mode (Cmd+Q is the prime example —
	// a person can quit while the game runs, so the control API must be able to as well).
	if control.req.op == "menu" {
		if !platform_menu_action(control.req.name) {
			control_fail(fmt.tprintf("unknown or unsupported menu action %q on this platform", control.req.name))
			return
		}
		control_ok()
		return
	}
	if control.req.op == "oskey" {
		if !platform_post_key_event(control.req.key, control.req.ctrl, control.req.shift) {
			control_fail("OS-level key events are not available on this platform, or the key is unknown")
			return
		}
		control_ok()
		return
	}
	if app.game_mode {
		control_fail("the window is hidden while the game runs")
		return
	}
	control.stage = .Lookup
	app.dirty = true
}

control_answer :: proc(reply: string) {
	delete(control.raw)
	control.raw = ""
	delete(control.req.op)
	delete(control.req.name)
	delete(control.req.text)
	delete(control.req.key)
	control.req = {}
	control.stage = .Idle
	control.click = 0
	control.wait_age = 0
	sync.mutex_lock(&control.lock)
	control.reply = reply
	sync.mutex_unlock(&control.lock)
	sync.sema_post(&control.answered)
}

control_fail :: proc(message: string) {
	data, _ := json.marshal(struct {ok: bool, error: string} {false, message}, allocator = context.temp_allocator)
	control_answer(strings.clone(string(data)))
}

control_ok :: proc() {
	control_answer(strings.clone(`{"ok":true}`))
}

// Called by `interact` for every interactive widget while a request is waiting on this frame.
control_record :: proc(wid: u64, r: Rect, focusable, enabled: bool) -> (clicked: bool) {
	if control.stage == .Idle || !focusable {
		return
	}
	name := ui.last_label if ui.last_id == wid else ""
	scroll_key := u64(0)
	if len(ui.scroll_stack) > 0 {scroll_key = ui.scroll_stack[len(ui.scroll_stack) - 1]}
	append(&control.items, Control_Item{wid, name, r, ui.clip, ui.layer, enabled, scroll_key})
	if enabled && control.stage == .Activate && control.click == wid {
		ui.focus = wid
		ui.focus_visible = false // as for a mouse click: no keyboard ring
		ui.double = control.req.double
		control.doubled = control.req.double
		// Answer now: the click handler may open a modal file dialog that blocks this frame until a person closes
		// it. The next request still sees the result, since it is only handled at the end of a later frame.
		control_ok()
		return true
	}
	return
}

control_find :: proc(name: string) -> (Control_Item, bool) {
	for item in control.items {
		if item.name == name && item.enabled {return item, true}
	}
	for item in control.items {
		if item.name == name {return item, true}
	}
	return {}, false
}

// Runs after every frame. While a request is waiting, the widgets this frame drew answer it.
control_end_frame :: proc() {
	defer clear(&control.items)
	if control.doubled {
		ui.double = false
		control.doubled = false
	}
	switch control.stage {
	case .Idle:
		return
	case .Activate:
		// Still waiting: the widget was not drawn again this frame, so the click never landed. A click can
		// legitimately miss one frame (the target scrolled or was mid-layout when the lookup ran), so only
		// fail after a few frames — but never wait forever, or a widget that vanished for good would wedge
		// the control pipe (replies are strictly serialized).
		control.wait_age += 1
		app.dirty = true
		if control.wait_age < 4 {
			return
		}
		control_fail(fmt.tprintf("%s was not drawn again, so it could not be clicked", control.req.name))
		return
	case .Settle:
		if control.req.op == "capture" {
			switch gfx_capture_status() {
			case .Pending:
				// No drawable this frame (occluded or mid-resize): the write lands in a later frame.
				control.wait_age += 1
				app.dirty = true
				if control.wait_age < 8 {
					return
				}
				control_fail("the capture never completed: the window gave no drawable to copy")
				return
			case .Failed:
				control_fail(fmt.tprintf("could not write the capture to %q", control.req.text))
				app.dirty = true
				return
			case .Done:
			}
		}
		control_ok()
		app.dirty = true
		return
	case .Lookup:
	}
	req := &control.req
	switch req.op {
	case "widgets":
		control_answer(control_widgets())
	case "state":
		control_answer(control_state())
	case "click", "focus":
		item, found := control_find(req.name)
		if !found {
			control_fail(fmt.tprintf("no widget named %q on screen (see `ferro ui widgets`)", req.name))
			return
		}
		if !item.enabled {
			control_fail(fmt.tprintf("%s is blocked by an open dialog, menu or the theme editor's picker", req.name))
			return
		}
		scroll_focus_into_view(Focus_Item{item.wid, item.r, item.clip, item.layer, item.scroll_key})
		app.dirty = true
		if req.op == "focus" {
			ui.focus = item.wid
			ui.focus_visible = true
			control_ok()
			return
		}
		control.click = item.wid
		control.stage = .Activate
	case "type":
		for ch in req.text {append(&ui.typed, ch)}
		control.stage = .Settle
		app.dirty = true
	case "key":
		if !control_key(req.key, req.ctrl, req.shift) {
			control_fail(fmt.tprintf("unknown key %q", req.key))
			return
		}
		control.stage = .Settle
		app.dirty = true
	case "capture":
		// Writes the frame being presented right now as a PNG (macOS only; see gfx_capture_request).
		// The file exists by the time the reply arrives because the write happens inside gfx_frame.
		if req.text == "" {
			control_fail(`capture needs a "text" field with the output path`)
			return
		}
		if !gfx_capture_request(req.text) {
			control_fail("frame capture is not available on this platform (Windows uses scripts/ui-shot.ps1)")
			return
		}
		control.stage = .Settle
		app.dirty = true
	case "hover":
		// Moves the pointer over a widget without pressing: the platform layer's mouse-move input,
		// so hover-only affordances (screenshot actions, card tints) can be driven by name.
		item, found := control_find(req.name)
		if !found {
			control_fail(fmt.tprintf("no widget named %q on screen (see `ferro ui widgets`)", req.name))
			return
		}
		ui.mouse = {item.r.x + item.r.w / 2, item.r.y + item.r.h / 2}
		control.stage = .Settle
		app.dirty = true
	case "wheel":
		// Turns the wheel over a widget (or wherever the pointer already is when no name is given):
		// the same per-frame input state the platform layer fills, so scroll areas react exactly as
		// they do to a real wheel. On Windows scripts/ui-shot.ps1 -Wheel covers this with real input.
		if req.name != "" {
			item, found := control_find(req.name)
			if !found {
				control_fail(fmt.tprintf("no widget named %q on screen (see `ferro ui widgets`)", req.name))
				return
			}
			ui.mouse = {item.r.x + item.r.w / 2, item.r.y + item.r.h / 2}
		}
		notches, scan_ok := strconv.parse_f64(strings.trim_space(req.text))
		if !scan_ok {
			control_fail(`wheel needs a "text" field with the number of notches (positive = up)`)
			return
		}
		ui.wheel += f32(notches)
		control.stage = .Settle
		app.dirty = true
	case:
		control_fail(fmt.tprintf("unknown op %q (widgets, state, click, focus, type, key, capture, hover, wheel)", req.op))
	}
}

// Queues a key press the way WM_KEYDOWN (and, for keys that produce one, WM_CHAR) would.
control_key :: proc(key: string, ctrl, shift: bool) -> bool {
	vk: u32
	char: rune
	switch strings.to_lower(key, context.temp_allocator) {
	case "escape", "esc":
		ui.escape = true
		return true
	case "enter", "return": vk, char = VK_RETURN, '\r'
	case "space": vk, char = VK_SPACE, ' '
	case "backspace": vk, char = VK_BACK, '\b'
	case "tab": vk = VK_TAB
	case "left": vk = VK_LEFT
	case "right": vk = VK_RIGHT
	case "up": vk = VK_UP
	case "down": vk = VK_DOWN
	case "f5": vk = VK_F5
	case:
		if len(key) != 1 {return false}
		c := key[0]
		if c >= 'a' && c <= 'z' {c -= 32}
		if !((c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9')) {return false}
		vk = u32(c)
	}
	append(&ui.keys, Key_Event{vk, ctrl, shift, false})
	if char != 0 && !ctrl {append(&ui.typed, char)}
	return true
}

control_widgets :: proc() -> string {
	Widget :: struct {
		name:                    string,
		x, y, w, h:              int,
		layer:                   int,
		enabled, focused, visible: bool,
	}
	out := make([dynamic]Widget, context.temp_allocator)
	for item in control.items {
		if item.name == "" {continue}
		c, r := item.clip, item.r
		visible := r.x < c.x + c.w && r.x + r.w > c.x && r.y < c.y + c.h && r.y + r.h > c.y
		append(&out, Widget{item.name, int(r.x), int(r.y), int(r.w), int(r.h), item.layer, item.enabled, ui.focus == item.wid, visible})
	}
	data, _ := json.marshal(struct {ok: bool, scale: f32, widgets: []Widget} {true, ui.scale, out[:]}, allocator = context.temp_allocator)
	return strings.clone(string(data))
}

control_state :: proc() -> string {
	selected_id, selected_name: string
	if inst, ok := selected_instance(); ok {selected_id, selected_name = inst.id, inst.name}
	// Scroll offsets keyed by scroll area, so a verification run can assert that a wheel actually
	// moved a list instead of inferring it from widget positions.
	scrolls := make(map[string]f32, context.temp_allocator)
	for k, v in ui.scroll {
		// The keys are fnv hashes of the label strings; keep the stable, well-known ones readable.
		name := fmt.tprintf("%x", k)
		for known in KNOWN_SCROLL_KEYS {
			if id(known) == k {
				name = strings.clone(known, context.temp_allocator)
				break
			}
		}
		scrolls[name] = v
	}
	data, _ := json.marshal(
		struct {
			ok:                  bool,
			page, tab, menu:     string,
			dialog:              string,
			selected:            string,
			selected_name:       string,
			status, error:       string,
			operation:           string,
			launching:           string,
			running:             bool,
			instances:           int,
			demo:                bool,
			mouse_x, mouse_y:    f32,
			scrolls:             map[string]f32,
		} {
			true,
			fmt.tprint(app.page),
			fmt.tprint(app.tab),
			fmt.tprint(app.menu),
			fmt.tprint(app.dialog.kind),
			selected_id,
			selected_name,
			app.status,
			app.error,
			// The label outlives the operation (finish handlers read it), so only report it while one is running.
			app.op.label if app.op.request != 0 else "",
			app.launch.stage,
			app.launch.running,
			len(app.instances),
			app.demo,
			ui.mouse.x, ui.mouse.y,
			scrolls,
		},
		allocator = context.temp_allocator,
	)
	return strings.clone(string(data))
}

// Scroll-area labels verification cares about; scroll keys in `state` use these names when they match.
KNOWN_SCROLL_KEYS :: []string{"instances", "results", "overview", "content", "log", "instance-settings", "import-sources", "versions", "launch-check", "diag-preview", "diag-desc"}
