package ferro_ui

// Keyboard input and focus navigation. Widgets still use the immediate-mode mouse path; this file turns key
// messages into per-frame events, moves focus through the previous frame's draw order, and applies app shortcuts.

import win "core:sys/windows"

// Focus loss means the key-up may never reach us; don't let stale modifiers reinterpret the next keys.
keyboard_focus_lost :: proc() {
	ui.ctrl_down = false
	ui.shift_down = false
	clear(&ui.keys)
	app.dirty = true
}

// Tracks modifiers ourselves: verification input (and any SendMessage input) doesn't affect GetKeyState.
keyboard_key :: proc(wparam: win.WPARAM, down: bool) {
	vk := u32(wparam)
	switch vk {
	case win.VK_SHIFT, win.VK_LSHIFT, win.VK_RSHIFT:
		ui.shift_down = down
		return
	case win.VK_CONTROL, win.VK_LCONTROL, win.VK_RCONTROL:
		ui.ctrl_down = down
		return
	}
	if !down {
		return
	}
	if vk == win.VK_ESCAPE {
		ui.escape = true
	} else {
		append(&ui.keys, Key_Event{vk, ui.ctrl_down, ui.shift_down, false})
	}
	app.dirty = true
}

// Marks every unconsumed press of `vk` this frame as used; modifier combinations don't count unless asked for.
take_key :: proc(vk: u32, include_ctrl := false) -> bool {
	found := false
	for &k in ui.keys {
		if k.consumed || k.vk != vk || (!include_ctrl && k.ctrl) {continue}
		k.consumed = true
		found = true
	}
	return found
}

// Plain Enter or Space, for the focused control. As with :focus-visible, using the keyboard reveals the ring.
take_activation :: proc() -> bool {
	found := false
	for &k in ui.keys {
		if k.consumed || k.ctrl || (k.vk != win.VK_RETURN && k.vk != win.VK_SPACE) {continue}
		k.consumed = true
		found = true
	}
	if found {ui.focus_visible = true}
	return found
}

focus_layer :: proc() -> int {
	if update_restarting() {return 3} // the restart overlay has no controls: keys reach nothing underneath
	if app.dialog.kind != .None {return 2}
	if app.menu != .None {return 1}
	return 0
}

// Adjusts a focused control's owning scroll area just enough to show the whole control where it fits.
scroll_focus_into_view :: proc(item: Focus_Item) {
	if item.scroll_key == 0 {
		return
	}
	clip := item.clip
	margin := 4 * ui.scale
	top := clip.y + margin
	bottom := clip.y + clip.h - margin
	offset := ui.scroll[item.scroll_key]
	next := offset
	if item.r.h > clip.h - 2 * margin || item.r.y < top {
		next += top - item.r.y
	} else if item.r.y + item.r.h > bottom {
		next -= item.r.y + item.r.h - bottom
	}
	if next != offset {
		ui.scroll[item.scroll_key] = next
		ui.clicked = true
	}
}

// Moves focus through the widgets of one layer in draw order, wrapping at the ends (which is also the dialog focus trap).
move_focus :: proc(delta, layer: int) -> bool {
	count := 0
	current := -1
	for item in ui.focus_order {
		if item.layer != layer {continue}
		if item.wid == ui.focus && current < 0 {current = count}
		count += 1
	}
	if count == 0 {
		return false
	}
	target := 0 if delta >= 0 else count - 1
	if current >= 0 {
		target = (current + delta) % count
		if target < 0 {target += count}
	}
	nth := 0
	for item in ui.focus_order {
		if item.layer != layer {continue}
		if nth == target {
			ui.focus = item.wid
			scroll_focus_into_view(item)
			ui.focus_visible = true
			return true
		}
		nth += 1
	}
	return false
}

// Arrow-key movement inside one horizontal row of options (tabs and segmented controls). This moves focus only;
// Enter or Space then chooses the focused option.
move_row_focus :: proc(prefix: string, options: []string) {
	focused := -1
	for opt, i in options {
		if ui.focus == id(concat({prefix, opt})) {
			focused = i
			break
		}
	}
	if focused < 0 {
		return
	}
	delta := 0
	if take_key(win.VK_LEFT) {delta -= 1}
	if take_key(win.VK_RIGHT) {delta += 1}
	if delta == 0 {
		return
	}
	count := len(options)
	next := (focused + delta) % count
	if next < 0 {next += count}
	ui.focus = id(concat({prefix, options[next]}))
	ui.focus_visible = true
}

// The click behaviour of a top-level navigation item, shared by mouse and Ctrl+1..4.
activate_nav_page :: proc(p: Page) {
	if p == .Browse && app.browse_target == "" {
		if inst, ok := selected_instance(); ok {replace(&app.browse_target, inst.id)}
	}
	current := nav_page_of(app.page)
	if p == current && app.page != p {app.page = p} else {navigate(p)}
	ui.focus = id(concat({"top:", PAGE_NAMES[p]}))
	ui.focus_visible = true
}

focus_search :: proc() -> bool {
	wid: u64
	#partial switch app.page {
	case .Instances:
		wid = id("field:Search instances")
	case .Browse:
		wid = id(concat({"field:", browse_search_label()}))
	case .Instance:
		if app.tab == .Logs {wid = id("field:Search this log")}
	}
	if wid == 0 {
		return false
	}
	ui.focus = wid
	ui.focus_visible = true
	return true
}

// F5 mirrors the refresh buttons that exist on the current page. Other pages intentionally do nothing.
refresh_current :: proc() -> bool {
	if app.page != .Instance {
		return false
	}
	inst, ok := selected_instance()
	if !ok {
		return false
	}
	#partial switch app.tab {
	case .Logs:
		app.logs.list_request = send(struct {op, instance: string} {"list_logs", inst.id})
		logs_read(0)
		return true
	case .Screenshots, .Worlds:
		saves_request(inst.id)
		return true
	case:
		return false
	}
}

// Applies focus traversal and global shortcuts before widgets draw, using last frame's focus order.
keyboard_begin_frame :: proc() {
	layer := focus_layer()
	for &k in ui.keys {
		if k.consumed {continue}
		if k.ctrl {
			if layer == 0 {
				if k.vk >= 0x31 && k.vk <= 0x34 { // Ctrl+1..4: Home, Instances, Browse, Settings
					activate_nav_page(NAV_PAGES[int(k.vk - 0x31)])
					k.consumed = true
				} else if k.vk == 0x46 && focus_search() { // Ctrl+F
					k.consumed = true
				}
			}
			continue
		}
		if k.vk == win.VK_TAB {
			move_focus(-1 if k.shift else 1, layer)
			k.consumed = true
			continue
		}
		if layer == 0 && k.vk == win.VK_F5 {
			refresh_current()
			k.consumed = true
			continue
		}
		if layer == 1 {
			delta := 0
			switch k.vk {
			case win.VK_UP, win.VK_LEFT: delta = -1
			case win.VK_DOWN, win.VK_RIGHT: delta = 1
			}
			if delta != 0 {
				move_focus(delta, layer)
				k.consumed = true
			}
		}
	}
}

// Focus rings are collected while widgets draw and painted at the end so they sit above the widget backgrounds.
draw_focus_rings :: proc() {
	if len(ui.focus_rings) == 0 {
		return
	}
	g := &app.gfx
	for ring in ui.focus_rings {
		set_clip(g, ring.clip)
		draw_slot(g, .Focus, inset(ring.r, -2 * ui.scale))
	}
	clear_clip(g)
	clear(&ui.focus_rings)
}
