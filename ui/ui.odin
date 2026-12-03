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

UI :: struct {
	mouse:          [2]f32,
	mouse_down:     bool,
	mouse_pressed:  bool,
	mouse_released: bool,
	active:         u64,
	focus:          u64,
	typed:          [dynamic]rune,
	cursor:         Cursor,
	scale:          f32,
	clicked:        bool, // some widget was clicked this frame, so state changed and another frame is needed
	wheel:          f32, // notches scrolled since the last frame (positive = up)
	clip:           Rect,
	scroll:         map[u64]f32,
	modal:          bool, // a dialog is open: only widgets drawn inside it (`in_modal`) react
	in_modal:       bool,
	escape:         bool,
}

NO_CLIP_RECT :: Rect{-1e9, -1e9, 2e9, 2e9}

ui: UI

id :: proc(label: string) -> u64 {
	return hash.fnv64a(transmute([]u8)label)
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

// Interaction for a clickable region. A click is press and release over the same widget.
interact :: proc(wid: u64, r: Rect) -> (clicked, hovered, pressed: bool) {
	// Behind an open dialog nothing reacts, and nothing may touch the press state either: a button with the same
	// label under the dialog would otherwise swallow the dialog button's click.
	if ui.modal && !ui.in_modal {
		return
	}
	hovered = contains(r, ui.mouse) && contains(ui.clip, ui.mouse)
	if hovered {
		ui.cursor = .Hand
		if ui.mouse_pressed {ui.active = wid}
	}
	pressed = ui.active == wid && ui.mouse_down
	if ui.active == wid && ui.mouse_released {
		clicked = hovered
		ui.active = 0
	}
	if clicked {ui.clicked = true}
	return
}

ui_end_frame :: proc() {
	if ui.mouse_released {ui.active = 0}
	if ui.mouse_pressed && ui.focus != 0 && ui.active == 0 {ui.focus = 0}
	ui.mouse_pressed, ui.mouse_released = false, false
	ui.wheel = 0
	ui.escape = false
	clear(&ui.typed)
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
	clear_clip(g)
	if content_h > r.h {
		thumb := max(r.h * r.h / content_h, 24 * ui.scale)
		y := r.y + (-offset) / (content_h - r.h) * (r.h - thumb)
		fill(g, {r.x + r.w - 4 * ui.scale, y, 3 * ui.scale, thumb}, t.colors.border, 2 * ui.scale)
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

// Soft-edged shape, like ink bleeding into wet paper.
wash :: proc(g: ^Gfx, r: Rect, color: Color, feather: f32) {
	push_quad(g, Quad{rect = {r.x, r.y, r.w, r.h}, color = color, params = {feather, 0, 0, feather}})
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

seed_of :: proc(label: string) -> f32 {
	return f32(id(label) % 997) / 37
}

Button_Style :: enum {
	Primary,
	Secondary,
	Ghost,
}

button :: proc(g: ^Gfx, fonts: ^Fonts, t: ^Theme, label: string, r: Rect, style := Button_Style.Secondary, key := "") -> bool {
	clicked, hovered, pressed := interact(id(concat({"button:", label, key})), r)
	c := &t.colors
	bg, fg, border: Color
	switch style {
	case .Primary:
		bg, fg, border = c.accent_hover if hovered else c.accent, c.accent_text, {}
	case .Secondary:
		bg, fg, border = c.surface_hover if hovered else c.surface, c.text, c.border
	case .Ghost:
		bg, fg, border = c.surface_hover if hovered else {}, c.text, {}
	}
	if pressed {bg.rgb *= 0.9}
	if style == .Primary && t.decor.brush {
		// A loaded brush dragged a little past the button's bounds.
		brush_stroke(g, {r.x - 10 * ui.scale, r.y - 3 * ui.scale, r.w + 26 * ui.scale, r.h + 6 * ui.scale}, bg, seed_of(label))
	} else if t.decor.brush {
		// Other buttons are a pale ink wash that darkens under the cursor.
		ink := c.text
		ink.a = 0.10 if hovered else (0.05 if style == .Secondary else 0)
		if pressed {ink.a += 0.05}
		wash(g, r, ink, 5 * ui.scale)
	} else {
		outline(g, r, bg, border, t.radius * ui.scale, 1 if border.a > 0 else 0)
	}
	tw := text_width(&fonts.body, label)
	draw_text(g, &fonts.body, label, r.x + (r.w - tw) / 2, r.y + (r.h - fonts.body.height) / 2, fg)
	return clicked
}

// Single-line text input. Returns true when Enter is pressed while focused.
text_field :: proc(g: ^Gfx, fonts: ^Fonts, t: ^Theme, field: ^Text_Field, placeholder: string, r: Rect) -> (submitted: bool) {
	wid := id(concat({"field:", placeholder}))
	_, hovered, _ := interact(wid, r)
	if hovered {
		ui.cursor = .Text
		if ui.mouse_pressed {ui.focus = wid}
	}
	focused := ui.focus == wid
	if focused {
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
		w := draw_text(g, &fonts.body, fit_text(&fonts.body, text, r.w - 2 * pad), r.x + pad, ty, c.text)
		if focused {fill(g, {r.x + pad + w + 1, ty, 1.5 * ui.scale, fonts.body.height}, c.accent)}
	}
	return
}

// Background of inputs: a bordered box, or for brush themes a faint wash ruled by an ink line.
field_box :: proc(g: ^Gfx, t: ^Theme, r: Rect, focused := false) {
	c := &t.colors
	if t.decor.brush {
		ink := c.text
		ink.a = 0.045
		wash(g, r, ink, 4 * ui.scale)
		line := c.accent if focused else c.border
		h := 2 * ui.scale if focused else ui.scale
		fill(g, {r.x, r.y + r.h - h, r.w, h}, line)
		return
	}
	outline(g, r, c.surface, c.accent if focused else c.border, t.radius * ui.scale, 1.5 * ui.scale if focused else ui.scale)
}

// Row of mutually exclusive options; returns the selected index.
segmented :: proc(g: ^Gfx, fonts: ^Fonts, t: ^Theme, options: []string, selected: int, r: Rect) -> int {
	c := &t.colors
	field_box(g, t, r)
	w := r.w / f32(len(options))
	result := selected
	for opt, i in options {
		cell := Rect{r.x + f32(i) * w, r.y, w, r.h}
		clicked, hovered, _ := interact(id(concat({"segment:", opt})), cell)
		if clicked {result = i}
		if i == selected && t.decor.brush {
			brush_stroke(g, inset(cell, 4 * ui.scale), c.accent, seed_of(opt))
		} else if i == selected {
			fill(g, inset(cell, 3 * ui.scale), c.accent, (t.radius - 2) * ui.scale)
		} else if hovered {
			fill(g, inset(cell, 3 * ui.scale), c.surface_hover, (t.radius - 2) * ui.scale)
		}
		tw := text_width(&fonts.body, opt)
		draw_text(g, &fonts.body, opt, cell.x + (w - tw) / 2, cell.y + (r.h - fonts.body.height) / 2, c.accent_text if i == selected else c.text)
	}
	return result
}

// Text tabs; the active one is underlined (a brush stroke in brush themes). Returns the selected index.
tabs :: proc(g: ^Gfx, fonts: ^Fonts, t: ^Theme, options: []string, selected: int, x, y: f32) -> int {
	c := &t.colors
	s := ui.scale
	result := selected
	cx := x
	for opt, i in options {
		w := text_width(&fonts.body, opt)
		r := Rect{cx - 8 * s, y - 6 * s, w + 16 * s, fonts.body.height + 12 * s}
		clicked, hovered, _ := interact(id(concat({"tab:", opt})), r)
		if clicked {result = i}
		draw_text(g, &fonts.body, opt, cx, y, c.text if i == selected || hovered else c.text_muted)
		if i == selected {
			if t.decor.brush {
				brush_stroke(g, {cx - 4 * s, y + fonts.body.height + 4 * s, w + 16 * s, 6 * s}, c.accent, seed_of(opt))
			} else {
				fill(g, {cx, y + fonts.body.height + 6 * s, w, 2 * s}, c.accent, s)
			}
		}
		cx += w + 36 * s
	}
	return result
}

// Horizontal slider snapping to `step`; drag anywhere on it. Returns the new value.
slider :: proc(g: ^Gfx, t: ^Theme, key: string, value, lo, hi, step: int, r: Rect) -> int {
	c := &t.colors
	s := ui.scale
	_, hovered, pressed := interact(id(concat({"slider:", key})), r)
	v := clamp(value, lo, hi)
	if pressed && hi > lo {
		frac := clamp((ui.mouse.x - r.x) / r.w, 0, 1)
		v = clamp(lo + int(math.round(frac * f32(hi - lo) / f32(step))) * step, lo, hi)
		ui.clicked = true
	}
	frac := f32(v - lo) / f32(max(hi - lo, 1))
	mid := r.y + r.h / 2
	fill(g, {r.x, mid - 2 * s, r.w, 4 * s}, c.track, 2 * s)
	if t.decor.brush {
		brush_stroke(g, {r.x - 2 * s, mid - 5 * s, max(frac * r.w + 8 * s, 12 * s), 10 * s}, c.accent, seed_of(key))
	} else {
		fill(g, {r.x, mid - 2 * s, frac * r.w, 4 * s}, c.accent, 2 * s)
	}
	knob := (11 if hovered || pressed else 9) * s
	fill(g, {r.x + frac * r.w - knob, mid - knob, knob * 2, knob * 2}, c.accent, knob)
	return v
}
