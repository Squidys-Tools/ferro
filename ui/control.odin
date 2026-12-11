package ferro_ui

// Programmatic control. Anything a person can do in the window is also an API: ferro-ui serves the named pipe
// `\\.\pipe\ferro-ui-<pid>` (local clients only; `ferro ui` is the client). Each request is one JSON line and gets
// one JSON reply line:
//   {"op":"widgets"}                         every interactive widget on screen: name, rect, layer, state
//   {"op":"state"}                           page, tab, dialog, menu, selected instance, toasts, running operation
//   {"op":"click","name":"button:Launch"}    activate a widget ("double":true for a double-click)
//   {"op":"focus","name":"field:Search instances"}
//   {"op":"type","text":"hello"}             text for the focused field, like WM_CHAR
//   {"op":"key","key":"tab","ctrl":false,"shift":false}
// Clicks and keys go through the same `interact` and keyboard paths as real input, so a widget covered by a dialog
// is exactly as unreachable as it is for a person, and no pixel coordinates are involved.

import "core:encoding/json"
import "core:fmt"
import "core:strings"
import "core:sync"
import win "core:sys/windows"
import "core:thread"

CONTROL_MESSAGE :: win.WM_APP + 3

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
	doubled:  bool, // a --double click set ui.double, which ends with its frame
}

control: Control

control_start :: proc() {
	thread.create_and_start(control_serve, self_cleanup = true, name = "ferro-ui-control")
}

// Pipe thread: one client at a time, requests answered in order.
control_serve :: proc() {
	name := win.utf8_to_wstring(fmt.tprintf(`\\.\pipe\ferro-ui-%d`, win.GetCurrentProcessId()))
	for {
		pipe := win.CreateNamedPipeW(name, win.PIPE_ACCESS_DUPLEX, win.PIPE_TYPE_BYTE | win.PIPE_READMODE_BYTE | win.PIPE_WAIT | win.PIPE_REJECT_REMOTE_CLIENTS, 1, 1 << 16, 1 << 16, 0, nil)
		if pipe == win.INVALID_HANDLE_VALUE {
			return
		}
		if win.ConnectNamedPipe(pipe, nil) || win.GetLastError() == win.ERROR_PIPE_CONNECTED {
			control_session(pipe)
		}
		win.DisconnectNamedPipe(pipe)
		win.CloseHandle(pipe)
	}
}

control_session :: proc(pipe: win.HANDLE) {
	pending: [dynamic]u8
	defer delete(pending)
	buf: [4096]u8
	for {
		n: u32
		if !win.ReadFile(pipe, &buf[0], len(buf), &n, nil) || n == 0 {
			return
		}
		append(&pending, ..buf[:n])
		for {
			end := -1
			for b, i in pending {
				if b == '\n' {end = i; break}
			}
			if end < 0 {break}
			line := strings.trim_space(string(pending[:end]))
			reply := control_call(line) if line != "" else ""
			remove_range(&pending, 0, end + 1)
			if reply == "" {continue}
			out := strings.concatenate({reply, "\n"})
			delete(reply)
			written: u32
			ok := win.WriteFile(pipe, raw_data(out), u32(len(out)), &written, nil)
			delete(out)
			if !ok {return}
		}
	}
}

// Hands one request to the UI thread and waits for its reply.
control_call :: proc(line: string) -> string {
	sync.mutex_lock(&control.lock)
	control.incoming = strings.clone(line)
	sync.mutex_unlock(&control.lock)
	win.PostMessageW(app.hwnd, CONTROL_MESSAGE, 0, 0)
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
		// Still waiting: the widget was not drawn again, so the click never landed.
		control_fail(fmt.tprintf("%s was not drawn again, so it could not be clicked", control.req.name))
		app.dirty = true
		return
	case .Settle:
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
	case:
		control_fail(fmt.tprintf("unknown op %q (widgets, state, click, focus, type, key)", req.op))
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
	case "enter", "return": vk, char = win.VK_RETURN, '\r'
	case "space": vk, char = win.VK_SPACE, ' '
	case "backspace": vk, char = win.VK_BACK, '\b'
	case "tab": vk = win.VK_TAB
	case "left": vk = win.VK_LEFT
	case "right": vk = win.VK_RIGHT
	case "up": vk = win.VK_UP
	case "down": vk = win.VK_DOWN
	case "f5": vk = win.VK_F5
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
		},
		allocator = context.temp_allocator,
	)
	return strings.clone(string(data))
}
