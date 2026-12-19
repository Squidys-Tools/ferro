package ferro_ui

// Tiny immediate-mode widget layer. Widgets are re-declared every frame; ids come from hashing a label.

import "core:hash"
import "core:math"
import "core:strings"
import "core:unicode/utf8"

Rect :: struct {
	x, y, w, h: f32,
}

Cursor :: enum {
	Arrow,
	Hand,
	Text,
}

Text_Field :: struct {
	text: strings.Builder,
}

Key_Event :: struct {
	vk:        u32,
	ctrl:      bool,
	shift:     bool,
	consumed:  bool,
}

Focus_Item :: struct {
	wid:        u64,
	r:          Rect,
	clip:       Rect,
	layer:      int, // 0 page, 1 menu, 2 dialog
	scroll_key: u64, // owning scroll_begin key, 0 outside a scroll area
}

UI :: struct {
	mouse:          [2]f32,
	mouse_down:     bool,
	mouse_pressed:  bool,
	mouse_released: bool,
	active:         u64,
	focus:          u64,
	focus_visible:  bool, // draw the ring: keyboard focus is visible until the mouse is used
	focus_items:    [dynamic]Focus_Item, // being collected this frame
	focus_order:    [dynamic]Focus_Item, // last frame's draw order, used by Tab and arrows
	focus_rings:    [dynamic]Focus_Item,
	keys:           [dynamic]Key_Event,
	ctrl_down:      bool,
	shift_down:     bool,
	typed:          [dynamic]rune,
	cursor:         Cursor,
	scale:          f32,
	clicked:        bool, // some widget was clicked this frame, so state changed and another frame is needed
	wheel:          f32, // notches scrolled since the last frame (positive = up)
	clip:           Rect,
	scroll:         map[u64]f32,
	scroll_stack:   [dynamic]u64, // scroll_begin keys, innermost last
	modal:          bool, // a dialog is open: only widgets drawn inside it (`in_modal`) react
	in_modal:       bool,
	layer:          int, // layer being drawn right now (see Focus_Item.layer)
	escape:         bool,
	double:         bool, // the press being released is the second of a double-click
	last_id:        u64, // the most recent `id` call, so `interact` can name its widget for programmatic control
	last_label:     string,
}

NO_CLIP_RECT :: Rect{-1e9, -1e9, 2e9, 2e9}

ui: UI

id :: proc(label: string) -> u64 {
	ui.last_id = hash.fnv64a(transmute([]u8)label)
	ui.last_label = label
	return ui.last_id
}

concat :: proc(parts: []string) -> string {
	return strings.concatenate(parts, context.temp_allocator)
}

contains :: proc(r: Rect, p: [2]f32) -> bool {
	return p.x >= r.x && p.x < r.x + r.w && p.y >= r.y && p.y < r.y + r.h
}

inset :: proc(r: Rect, d: f32) -> Rect {
	return {r.x + d, r.y + d, r.w - 2 * d, r.h - 2 * d}
}

// Interaction for a clickable region. A click is press and release over the same widget; Enter or Space activates
// the keyboard-focused widget, and a `ferro ui click` request (control.odin) activates it by name.
// Non-interactive hover regions pass `focusable = false` so they stay out of Tab order.
interact :: proc(wid: u64, r: Rect, focusable := true) -> (clicked, hovered, pressed: bool) {
	// Behind an open dialog nothing reacts, and nothing may touch the press state either: a button with the same
	// label under the dialog would otherwise swallow the dialog button's click.
	enabled := !((ui.modal && !ui.in_modal) || app.editor.picking)
	automated := control_record(wid, r, focusable, enabled)
	if !enabled {
		return
	}
	if focusable {
		scroll_key := u64(0)
		if len(ui.scroll_stack) > 0 {scroll_key = ui.scroll_stack[len(ui.scroll_stack) - 1]}
		item := Focus_Item{wid, r, ui.clip, ui.layer, scroll_key}
		append(&ui.focus_items, item)
		if ui.focus == wid {
			if ui.focus_visible {append(&ui.focus_rings, item)}
			if take_activation() {clicked = true}
		}
	}
	hovered = contains(r, ui.mouse) && contains(ui.clip, ui.mouse)
	if hovered {
		ui.cursor = .Hand
		if focusable && ui.mouse_pressed {
			ui.active = wid
			ui.focus = wid
			ui.focus_visible = false
		}
	}
	pressed = ui.active == wid && ui.mouse_down
	if ui.active == wid && ui.mouse_released {
		clicked = hovered
		ui.active = 0
	}
	if automated {clicked = true}
	if clicked {ui.clicked = true}
	return
}

ui_end_frame :: proc() {
	if ui.mouse_released {
		ui.active = 0
		ui.double = false
	}
	if ui.mouse_pressed && ui.focus != 0 && ui.active == 0 {ui.focus = 0}
	ui.mouse_pressed, ui.mouse_released = false, false
	ui.wheel = 0
	ui.escape = false
	clear(&ui.typed)
	clear(&ui.keys)
	// Replace only the layers that drew widgets this frame. While a menu or dialog is open the page underneath
	// keeps its previous order, so Tab still works the moment the layer closes.
	for layer in 0 ..< 3 {
		drew := false
		for item in ui.focus_items {
			if item.layer == layer {drew = true; break}
		}
		if !drew {continue}
		kept := 0
		for item in ui.focus_order {
			if item.layer != layer {
				ui.focus_order[kept] = item
				kept += 1
			}
		}
		resize(&ui.focus_order, kept)
		for item in ui.focus_items {
			if item.layer == layer {append(&ui.focus_order, item)}
		}
	}
}

set_clip :: proc(g: ^Gfx, r: Rect) {
	ui.clip = r
	g.clip = {r.x, r.y, r.x + r.w, r.y + r.h}
}

clear_clip :: proc(g: ^Gfx) {
	ui.clip = NO_CLIP_RECT
	g.clip = NO_CLIP
}

// Starts a clipped, wheel-scrollable region; returns the vertical offset to add to content positions.
// Finish it with `scroll_end`, passing the height the content took.
scroll_begin :: proc(g: ^Gfx, key: string, r: Rect) -> f32 {
	k := id(key)
	append(&ui.scroll_stack, k)
	if contains(r, ui.mouse) && ui.wheel != 0 && (!ui.modal || ui.in_modal) {
		ui.scroll[k] += ui.wheel * 60 * ui.scale
		ui.wheel = 0
		ui.clicked = true
	}
	set_clip(g, r)
	return ui.scroll[k]
}

scroll_end :: proc(g: ^Gfx, t: ^Theme, key: string, r: Rect, content_h: f32) {
	k := id(key)
	offset := clamp(ui.scroll[k], min(0, r.h - content_h), 0)
	if offset != ui.scroll[k] {
		ui.scroll[k] = offset
		ui.clicked = true
	}
	pop(&ui.scroll_stack)
	clear_clip(g)
	if content_h > r.h {
		thumb := max(r.h * r.h / content_h, 24 * ui.scale)
		y := r.y + (-offset) / (content_h - r.h) * (r.h - thumb)
		draw_slot(g, .Scrollbar, {r.x + r.w - 4 * ui.scale, y, 3 * ui.scale, thumb})
	}
}

scroll_reset :: proc(key: string) {
	ui.scroll[id(key)] = 0
}

fill :: proc(g: ^Gfx, r: Rect, color: Color, radius: f32 = 0) {
	push_quad(g, Quad{rect = {r.x, r.y, r.w, r.h}, color = color, params = {radius, 0, 0, 0}})
}

outline :: proc(g: ^Gfx, r: Rect, color, border: Color, radius, width: f32) {
	push_quad(g, Quad{rect = {r.x, r.y, r.w, r.h}, color = color, bcolor = border, params = {radius, width, 0, 0}})
}

paper :: proc(g: ^Gfx, r: Rect, color: Color, grain: f32) {
	push_quad(g, Quad{rect = {r.x, r.y, r.w, r.h}, color = color, params = {0, 0, 2, grain}})
}

// The seed makes each stroke unique but stable; derive it from something that doesn't change between frames.
brush_stroke :: proc(g: ^Gfx, r: Rect, color: Color, seed: f32) {
	push_quad(g, Quad{rect = {r.x, r.y, r.w, r.h}, uv = {seed, 0, 0, 0}, color = color, params = {0, 0, 3, 0}})
}

enso :: proc(g: ^Gfx, r: Rect, color: Color, seed: f32) {
	push_quad(g, Quad{rect = {r.x, r.y, r.w, r.h}, uv = {seed, 0, 0, 0}, color = color, params = {0, 0, 4, 0}})
}

mountains :: proc(g: ^Gfx, r: Rect, color: Color, seed, frequency: f32) {
	push_quad(g, Quad{rect = {r.x, r.y, r.w, r.h}, uv = {seed, frequency, 0, 0}, color = color, params = {0, 0, 5, 0}})
}

gradient :: proc(g: ^Gfx, r: Rect, top, bottom: Color, radius: f32) {
	push_quad(g, Quad{rect = {r.x, r.y, r.w, r.h}, color = top, bcolor = bottom, params = {radius, 0, 8, 0}})
}

seed_of :: proc(label: string) -> f32 {
	return f32(id(label) % 997) / 37
}

style :: proc(slot: Slot) -> Style {
	return app.theme.slots[slot]
}

// Text colour of a slot, falling back to the theme's text colour.
slot_text :: proc(slot: Slot) -> Color {
	c := app.theme.slots[slot].text
	return c if c.a > 0 else app.theme.colors.text
}

// Paints a slot's background in `r`. Every themable surface goes through here, so a theme's slot style (fill,
// border, radius, effect) applies everywhere that slot appears.
draw_slot :: proc(g: ^Gfx, slot: Slot, r: Rect, seed: f32 = 0) {
	st := app.theme.slots[slot]
	s := ui.scale
	switch st.effect {
	case .None, .Greyscale:
		if st.fill.a > 0 || (st.border_width > 0 && st.border.a > 0) {
			outline(g, r, st.fill, st.border, st.radius * s, st.border_width * s if st.border.a > 0 else 0)
		}
	case .Paper:
		paper(g, r, st.fill, st.strength if st.strength > 0 else 1)
		if st.border_width > 0 && st.border.a > 0 {outline(g, r, {}, st.border, st.radius * s, st.border_width * s)}
	case .Brush:
		// A loaded brush dragged a little past the rect.
		brush_stroke(g, {r.x - 6 * s, r.y - 2 * s, r.w + 16 * s, r.h + 4 * s}, st.fill, seed)
	case .Enso:
		size := min(r.w, r.h)
		enso(g, {r.x, r.y + (r.h - size) / 2, size, size}, st.fill, seed + 2.3)
	case .Mountains:
		far, near := st.fill, st.fill
		strength := st.strength if st.strength > 0 else 0.12
		far.a, near.a = st.fill.a * strength * 0.55, st.fill.a * strength
		mountains(g, {r.x, r.y + r.h * 0.42, r.w, r.h * 0.58}, far, 3.7 + seed, 1.6)
		mountains(g, {r.x, r.y + r.h * 0.58, r.w, r.h * 0.42}, near, 11.2 + seed, 2.4)
	case .Gradient:
		gradient(g, r, st.fill, st.border, st.radius * s)
	}
	if st.image != "" {
		draw_image(g, st.image, r, st.radius * s, st.image_opacity if st.image_opacity > 0 else 1)
	}
	if app.editor.picking {
		append(&app.editor.hits, Slot_Hit{slot, r})
	}
}

Button_Style :: enum {
	Primary,
	Secondary,
	Ghost,
	Danger,
}

button :: proc(g: ^Gfx, fonts: ^Fonts, t: ^Theme, label: string, r: Rect, kind := Button_Style.Secondary, key := "", icon: Maybe(Icon) = nil, draw := true, automation := "") -> bool {
	name := concat({"button:", label, key})
	if automation != "" {name = automation}
	clicked, hovered, pressed := interact(id(name), r)
	if !draw {return clicked}
	slot: Slot
	switch kind {
	case .Primary:
		slot = .Button_Primary_Hover if hovered || pressed else .Button_Primary
	case .Secondary:
		slot = .Button_Hover if hovered || pressed else .Button
	case .Ghost:
		slot = .Button_Ghost_Hover if hovered || pressed else .Content
	case .Danger:
		slot = .Button_Danger_Hover if hovered || pressed else .Button_Danger
	}
	if kind != .Ghost || hovered || pressed {draw_slot(g, slot, r, seed_of(label))}
	color := slot_text(slot) if kind != .Ghost || hovered else t.colors.text
	tw := text_width(&fonts.body, label)
	icon_w: f32 = 0
	if ic, has := icon.?; has {
		icon_w = 16 * ui.scale + (8 * ui.scale if label != "" else 0)
		glyph(g, ic, r.x + (r.w - tw - icon_w) / 2 + 8 * ui.scale, r.y + r.h / 2, color)
	}
	draw_text(g, &fonts.body, label, r.x + (r.w - tw - icon_w) / 2 + icon_w, r.y + (r.h - fonts.body.height) / 2, color)
	return clicked
}

// A square button showing only an icon (ghost until hovered unless `framed`).
icon_button :: proc(icon: Icon, r: Rect, key: string, framed := true, draw := true) -> bool {
	clicked, hovered, pressed := interact(id(concat({"icon:", key})), r)
	if !draw {return clicked}
	g := &app.gfx
	slot: Slot = .Button_Hover if hovered || pressed else .Button
	if !framed {slot = .Button_Ghost_Hover}
	if framed || hovered || pressed {draw_slot(g, slot, r)}
	glyph(g, icon, r.x + r.w / 2, r.y + r.h / 2, slot_text(slot) if framed || hovered else app.theme.colors.text_muted)
	return clicked
}

// Muted text that lights up on hover, e.g. "Back to Home"; returns true when clicked.
link :: proc(label: string, x, y: f32, icon: Maybe(Icon) = nil) -> bool {
	g, fonts, s := &app.gfx, &app.fonts, ui.scale
	icon_w: f32 = 0
	if _, has := icon.?; has {icon_w = 20 * s}
	w := text_width(&fonts.body, label) + icon_w
	clicked, hovered, _ := interact(id(concat({"link:", label})), {x - 4 * s, y - 4 * s, w + 8 * s, fonts.body.height + 8 * s})
	color := app.theme.colors.text if hovered else app.theme.colors.text_muted
	if ic, has := icon.?; has {glyph(g, ic, x + 7 * s, y + fonts.body.height / 2, color)}
	draw_text(g, &fonts.body, label, x + icon_w, y, color)
	return clicked
}

// A small labelled checkbox; returns the new state.
checkbox :: proc(key: string, on: bool, r: Rect, draw := true) -> bool {
	g, s := &app.gfx, ui.scale
	side := min(22 * s, r.h)
	box := Rect{r.x + r.w - side, r.y + (r.h - side) / 2, side, side}
	clicked, hovered, _ := interact(id(concat({"checkbox:", key})), box)
	result := !on if clicked else on
	if !draw {return result}
	draw_slot(g, .Input_Focus if result || hovered else .Input, box)
	if result {glyph(g, .Check, box.x + box.w / 2, box.y + box.h / 2, app.theme.colors.accent, small = true)}
	return result
}

// On/off switch drawn with the slider slots; returns the new state.
toggle :: proc(key: string, on: bool, r: Rect, draw := true) -> bool {
	g, s := &app.gfx, ui.scale
	track := Rect{r.x + r.w - 40 * s, r.y + (r.h - 22 * s) / 2, 40 * s, 22 * s}
	clicked, hovered, _ := interact(id(concat({"toggle:", key})), track)
	result := !on if clicked else on
	if !draw {return result}
	st := style(.Slider_Fill if result else .Slider)
	fill(g, track, st.fill, 11 * s)
	knob := (16 if hovered else 14) * s
	kx := track.x + track.w - 4 * s - knob if result else track.x + 4 * s
	draw_slot(g, .Slider_Knob, {kx, track.y + (track.h - knob) / 2, knob, knob})
	return result
}

// Single-line text input. Returns true when Enter is pressed while focused. Ctrl+V pastes the
// clipboard as if typed (the append-only editing model means paste is just more input); the macOS
// Edit menu's Paste item injects exactly this keystroke.
text_field :: proc(g: ^Gfx, fonts: ^Fonts, t: ^Theme, field: ^Text_Field, placeholder: string, r: Rect) -> (submitted: bool) {
	wid := id(concat({"field:", placeholder}))
	_, hovered, _ := interact(wid, r)
	if hovered {
		ui.cursor = .Text
		if ui.mouse_pressed {ui.focus = wid}
	}
	focused := ui.focus == wid
	if focused {
		for &k in ui.keys {
			if !k.consumed && k.ctrl && k.vk == 'V' {
				k.consumed = true
				if clip, ok := read_clipboard_text(); ok {
					// One line in, one line out: line breaks are dropped, the rest is typed text.
					for ch in clip {
						if ch >= ' ' {append(&ui.typed, ch)}
					}
				}
			}
		}
		for ch in ui.typed {
			switch ch {
			case '\b':
				s := strings.to_string(field.text)
				if len(s) > 0 {
					_, size := utf8.decode_last_rune_in_string(s)
					resize(&field.text.buf, len(s) - size)
				}
			case '\r':
				submitted = true
			case:
				if ch >= ' ' {strings.write_rune(&field.text, ch)}
			}
		}
	}
	c := &t.colors
	field_box(g, t, r, focused)
	pad := t.spacing * ui.scale
	text := strings.to_string(field.text)
	ty := r.y + (r.h - fonts.body.height) / 2
	if len(text) == 0 && !focused {
		draw_text(g, &fonts.body, placeholder, r.x + pad, ty, c.text_muted)
	} else {
		w := draw_text(g, &fonts.body, fit_text(&fonts.body, text, r.w - 2 * pad), r.x + pad, ty, slot_text(.Input))
		if focused {fill(g, {r.x + pad + w + 1, ty, 1.5 * ui.scale, fonts.body.height}, c.accent)}
	}
	return
}

// Background of inputs and other value boxes.
field_box :: proc(g: ^Gfx, t: ^Theme, r: Rect, focused := false) {
	draw_slot(g, .Input_Focus if focused else .Input, r)
}

// Row of mutually exclusive options; returns the selected index (or `selected` when nothing was clicked).
segmented :: proc(g: ^Gfx, fonts: ^Fonts, t: ^Theme, options: []string, selected: int, r: Rect, key := "") -> int {
	draw_slot(g, .Segmented, r)
	move_row_focus("segment:", options)
	w := r.w / f32(len(options))
	result := selected
	for opt, i in options {
		cell := Rect{r.x + f32(i) * w, r.y, w, r.h}
		clicked, hovered, _ := interact(id(concat({"segment:", key, opt})), cell)
		if clicked {result = i}
		color := slot_text(.Segmented)
		if i == selected {
			draw_slot(g, .Segmented_Item_Selected, inset(cell, 3 * ui.scale), seed_of(opt))
			color = slot_text(.Segmented_Item_Selected)
		} else if hovered {
			draw_slot(g, .Segmented_Item_Hover, inset(cell, 3 * ui.scale))
		}
		label := fit_text(&fonts.body, opt, w - 8 * ui.scale)
		tw := text_width(&fonts.body, label)
		draw_text(g, &fonts.body, label, cell.x + (w - tw) / 2, cell.y + (r.h - fonts.body.height) / 2, color)
	}
	return result
}

// Text tabs; the active one gets the `tab:selected` underline. Returns the selected index.
tabs :: proc(g: ^Gfx, fonts: ^Fonts, t: ^Theme, options: []string, selected: int, x, y: f32) -> int {
	s := ui.scale
	move_row_focus("tab:", options)
	result := selected
	cx := x
	for opt, i in options {
		w := text_width(&fonts.body, opt)
		r := Rect{cx - 8 * s, y - 6 * s, w + 16 * s, fonts.body.height + 12 * s}
		clicked, hovered, _ := interact(id(concat({"tab:", opt})), r)
		if clicked {result = i}
		draw_text(g, &fonts.body, opt, cx, y, slot_text(.Tab_Selected) if i == selected || hovered else slot_text(.Tab))
		if i == selected {
			draw_slot(g, .Tab_Selected, {cx, y + fonts.body.height + 6 * s, w, 2 * s}, seed_of(opt))
		}
		cx += w + 32 * s
	}
	return result
}

// Horizontal slider snapping to `step`; drag anywhere on it. Returns the new value.
slider :: proc(g: ^Gfx, t: ^Theme, key: string, value, lo, hi, step: int, r: Rect) -> int {
	s := ui.scale
	wid := id(concat({"slider:", key}))
	_, hovered, pressed := interact(wid, r)
	v := clamp(value, lo, hi)
	if ui.focus == wid {
		delta := 0
		if take_key(VK_LEFT) {delta -= step}
		if take_key(VK_DOWN) {delta -= step}
		if take_key(VK_RIGHT) {delta += step}
		if take_key(VK_UP) {delta += step}
		if delta != 0 {
			v = clamp(v + delta, lo, hi)
			ui.clicked = true
		}
	}
	if pressed && hi > lo {
		frac := clamp((ui.mouse.x - r.x) / r.w, 0, 1)
		v = clamp(lo + int(math.round(frac * f32(hi - lo) / f32(step))) * step, lo, hi)
		ui.clicked = true
	}
	frac := f32(v - lo) / f32(max(hi - lo, 1))
	mid := r.y + r.h / 2
	draw_slot(g, .Slider, {r.x, mid - 2 * s, r.w, 4 * s})
	draw_slot(g, .Slider_Fill, {r.x, mid - 2 * s, max(frac * r.w, 4 * s), 4 * s}, seed_of(key))
	knob := (9 if hovered || pressed else 7) * s
	draw_slot(g, .Slider_Knob, {r.x + frac * r.w - knob, mid - knob, knob * 2, knob * 2})
	return v
}

// A thin progress bar.
progress_bar :: proc(g: ^Gfx, r: Rect, done, total: u64) {
	draw_slot(g, .Progress, r)
	if total > 0 {
		draw_slot(g, .Progress_Fill, {r.x, r.y, max(r.w * f32(done) / f32(total), r.h), r.h})
	}
}
