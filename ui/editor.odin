package ferro_ui

// The theme editor. It edits a draft theme file in memory and rebuilds the live theme on every change, so the
// whole window is the preview. "Pick from window" lets you click any part of the UI to jump to its slot.
// Saving writes `<themes_dir>/<id>.json`; the built-in theme is never modified, editing it makes a copy.

import "base:runtime"
import "core:encoding/json"
import "core:os"
import "core:path/filepath"
import "core:reflect"
import "core:strings"
import win "core:sys/windows"

Slot_Hit :: struct {
	slot: Slot,
	r:    Rect,
}

Editor_Item :: enum {
	Base,
	Fonts,
	Color,
	Slot,
}

Editor :: struct {
	draft:       Theme_File,
	id:          string,
	item:        Editor_Item,
	color_index: int,
	slot:        Slot,
	channel:     int, // 0 fill, 1 border, 2 text
	name:        Text_Field,
	hex:         [2]Text_Field,
	image:       Text_Field,
	picking:     bool,
	back_page:   Page,
	hits:        [dynamic]Slot_Hit,
	dirty:       bool,
	fonts:       [dynamic]string,
	store:       Store,
}

COLOR_NAMES :: proc() -> []string {
	return reflect.struct_field_names(Theme_Colors)
}

editor_alloc :: proc() -> runtime.Allocator {
	return store_allocator(&app.editor.store)
}

// Opens the editor on the current theme; the built-in theme is copied into a new file id.
editor_open :: proc() {
	e := &app.editor
	a := store_reset(&e.store)
	e.draft = {}
	if app.theme.owned {
		path, _ := filepath.join({app.themes_dir, concat({app.theme_file, ".json"})}, context.temp_allocator)
		if file, ok := theme_read(path, a); ok {e.draft = file}
		e.id = strings.clone(app.theme_file, a)
	} else {
		e.draft.name = strings.clone("My theme", a)
		e.draft.canvas = strings.clone(color_hex(DEFAULT_CANVAS), a)
		e.draft.accent = strings.clone(color_hex(DEFAULT_ACCENT), a)
		id := "my-theme"
		for n := 2; os.exists(theme_path(id)); n += 1 {id = concat({"my-theme-", itoa(n)})}
		e.id = strings.clone(id, a)
	}
	if e.draft.colors == nil {e.draft.colors = make(map[string]string, a)}
	if e.draft.slots == nil {e.draft.slots = make(map[string]Slot_File, a)}
	field_set(&e.name, e.draft.name)
	e.item = .Base
	e.dirty = !app.theme.owned
	editor_list_fonts()
	navigate(.Theme_Editor)
	editor_rebuild()
}

itoa :: proc(n: int) -> string {
	buf: [20]u8
	return strings.clone(string(strconv_itoa(buf[:], n)), context.temp_allocator)
}

strconv_itoa :: proc(buf: []u8, n: int) -> []u8 {
	i := len(buf)
	v := n
	for {
		i -= 1
		buf[i] = u8('0' + v % 10)
		v /= 10
		if v == 0 {break}
	}
	return buf[i:]
}

theme_path :: proc(id: string) -> string {
	path, _ := filepath.join({app.themes_dir, concat({id, ".json"})}, context.temp_allocator)
	return path
}

editor_rebuild :: proc() {
	e := &app.editor
	e.draft.name = strings.clone(strings.to_string(e.name.text), editor_alloc())
	set_theme(theme_build(&e.draft, e.id))
}

editor_changed :: proc() {
	app.editor.dirty = true
	editor_rebuild()
}

editor_save :: proc() -> bool {
	e := &app.editor
	data, err := json.marshal(e.draft, {pretty = true, use_spaces = true, spaces = 2}, context.temp_allocator)
	if err != nil {
		replace(&app.error, "couldn't serialise the theme")
		return false
	}
	path := theme_path(e.id)
	tmp := concat({path, ".tmp"})
	// Write then rename, so the live-reload watcher never reads half a file.
	if os.write_entire_file(tmp, data) != nil {
		replace(&app.error, "couldn't write the theme file")
		return false
	}
	os.remove(path)
	os.rename(tmp, path)
	e.dirty = false
	replace(&app.theme_file, e.id)
	send(struct {op, theme: string} {"set_config", e.id})
	refresh_theme_list()
	return true
}

editor_close :: proc() {
	if app.editor.dirty {apply_theme(strings.clone(app.theme_file, context.temp_allocator))} // discard
	go_back()
}

editor_list_fonts :: proc() {
	e := &app.editor
	clear(&e.fonts)
	a := editor_alloc()
	for dir in ([]string{"C:\\Windows\\Fonts", filepath.join({app.themes_dir, "fonts"}, context.temp_allocator) or_else ""}) {
		entries, err := os.read_directory_by_path(dir, -1, context.temp_allocator)
		if err != nil {continue}
		for f in entries {
			lower := strings.to_lower(f.name, context.temp_allocator)
			if strings.has_suffix(lower, ".ttf") || strings.has_suffix(lower, ".otf") {append(&e.fonts, strings.clone(f.name, a))}
		}
	}
}

// After the frame: in pick mode, the last slot drawn under the click wins (it's the topmost).
editor_pick_end_frame :: proc() {
	e := &app.editor
	defer clear(&e.hits)
	if !e.picking {
		return
	}
	if ui.escape {
		e.picking = false
		app.page = .Theme_Editor
		return
	}
	best := -1
	for h, i in e.hits {
		if contains(h.r, ui.mouse) {best = i}
	}
	if best >= 0 {
		h := e.hits[best]
		g := &app.gfx
		// Outline what would be picked; drawn into the next frame's quads, so redraw.
		outline(g, inset(h.r, -1), {}, app.theme.colors.accent, style(h.slot).radius * ui.scale, 2 * ui.scale)
		if ui.mouse_pressed {
			e.picking = false
			e.item = .Slot
			e.slot = h.slot
			app.page = .Theme_Editor
			ui.mouse_pressed = false
		}
	}
}

// Swatch, hex field and H/S/V/A sliders. Returns the new colour and whether it changed.
color_editor :: proc(key: string, value: Color, field: ^Text_Field, x, y, w: f32) -> (Color, bool, f32) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	outline(g, {x, y, 42 * s, 42 * s}, value, t.colors.border, 6 * s, s)
	if ui.focus != id(concat({"field:", key})) {field_set(field, color_hex(value))}
	result, changed := value, false
	if text_field(g, fonts, t, field, key, {x + 54 * s, y, w - 54 * s, 42 * s}) {
		if c, ok := parse_hex(strings.to_string(field.text)); ok {result, changed = c, true}
	}
	h, sat, v := rgb_to_hsv(value)
	labels := [4]string{"Hue", "Saturation", "Brightness", "Opacity"}
	values := [4]int{int(h), int(sat * 100), int(v * 100), int(value.a * 100)}
	limits := [4]int{359, 100, 100, 100}
	cy := y + 54 * s
	for i in 0 ..< 4 {
		muted(labels[i], x, cy + 6 * s)
		nv := slider(g, t, concat({key, labels[i]}), values[i], 0, limits[i], 1, {x + 110 * s, cy, w - 110 * s, 28 * s})
		if nv != values[i] {
			values[i] = nv
			changed = true
			result = hsv_to_rgb(f32(values[0]), f32(values[1]) / 100, f32(values[2]) / 100, f32(values[3]) / 100)
		}
		cy += 34 * s
	}
	return result, changed, cy
}

page_theme_editor :: proc(r: Rect) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	e := &app.editor
	a := editor_alloc()
	page_title("Theme editor", r)

	// Toolbar
	bx := r.x + r.w
	tool :: proc(label: string, bx: ^f32, y: f32, kind := Button_Style.Secondary) -> bool {
		w := text_width(&app.fonts.body, label) + 28 * ui.scale
		bx^ -= w
		clicked := button(&app.gfx, &app.fonts, &app.theme, label, {bx^, y, w, 38 * ui.scale}, kind)
		bx^ -= 8 * ui.scale
		return clicked
	}
	if tool("Close", &bx, r.y) {editor_close(); return}
	if tool("Import...", &bx, r.y) {
		if path, ok := file_dialog(false, "", "Theme (*.json)\x00*.json\x00", "json"); ok {
			if _, readable := theme_read(path); !readable {
				replace(&app.error, "that file isn't a readable theme")
			} else {
				stem := filepath.stem(path)
				id := stem
				for n := 2; os.exists(theme_path(id)); n += 1 {id = concat({stem, "-", itoa(n)})}
				if win.CopyFileW(win.utf8_to_wstring(path, context.temp_allocator), win.utf8_to_wstring(theme_path(id), context.temp_allocator), false) {
					refresh_theme_list()
					choose_theme(id)
					editor_open()
				} else {
					replace(&app.error, "couldn't copy the theme into the themes folder")
				}
			}
		}
	}
	if tool("Export...", &bx, r.y) {
		if path, ok := file_dialog(true, concat({e.id, ".json"}), "Theme (*.json)\x00*.json\x00", "json"); ok {
			if data, err := json.marshal(e.draft, {pretty = true, use_spaces = true, spaces = 2}, context.temp_allocator); err == nil {
				if os.write_entire_file(path, data) != nil {replace(&app.error, "couldn't export the theme")}
			}
		}
	}
	if tool("Save", &bx, r.y, .Primary) && e.dirty {editor_save()}
	if tool("Pick from window", &bx, r.y) {
		e.picking = true
		app.page = .Home
	}

	y := r.y + fonts.title.height + 28 * s
	muted("Name", r.x, y + 12 * s)
	if text_field(g, fonts, t, &e.name, "Theme name", {r.x + 70 * s, y, 320 * s, 40 * s}) || strings.to_string(e.name.text) != e.draft.name {
		editor_changed()
	}
	muted(concat({"Saved as themes\\", e.id, ".json", "  ·  unsaved changes" if e.dirty else ""}), r.x + 406 * s, y + 12 * s)
	y += 56 * s

	// Left: everything that can be edited.
	list := Rect{r.x, y, 250 * s, r.y + r.h - y}
	offset := scroll_begin(g, "editor-list", list)
	ly := list.y + offset
	entry :: proc(label: string, selected: bool, x: f32, y: ^f32, w: f32) -> bool {
		h := max(34 * ui.scale, app.fonts.body.height + 12 * ui.scale)
		clicked := nav_item(concat({"editor:", label}), label, "", {x, y^, w, h}, selected)
		y^ += h + 2 * ui.scale
		return clicked
	}
	if entry("Background & accent", e.item == .Base, list.x, &ly, list.w - 10 * s) {e.item = .Base}
	if entry("Fonts & spacing", e.item == .Fonts, list.x, &ly, list.w - 10 * s) {e.item = .Fonts}
	muted("Colours", list.x + 12 * s, ly + 8 * s)
	ly += 32 * s
	for name, i in COLOR_NAMES() {
		if entry(name, e.item == .Color && e.color_index == i, list.x, &ly, list.w - 10 * s) {e.item = .Color; e.color_index = i}
	}
	muted("Parts of the window", list.x + 12 * s, ly + 8 * s)
	ly += 32 * s
	for name, slot in SLOT_NAMES {
		if entry(name, e.item == .Slot && e.slot == slot, list.x, &ly, list.w - 10 * s) {e.item = .Slot; e.slot = slot; e.channel = 0}
	}
	scroll_end(g, t, "editor-list", list, ly - offset - list.y)

	// Right: the selected item.
	px := list.x + list.w + 24 * s
	pw := min(r.x + r.w - px, 520 * s)
	area := Rect{px - 16 * s, y, r.x + r.w - px + 16 * s, r.y + r.h - y}
	poff := scroll_begin(g, "editor-panel", area)
	py := y + poff
	switch e.item {
	case .Base:
		muted("Everything else is derived from these two; text is kept readable automatically.", px, py)
		py += 30 * s
		muted("Background", px, py); py += 26 * s
		c, changed, ny := color_editor("canvas", t.colors.canvas, &e.hex[0], px, py, pw)
		if changed {e.draft.canvas = strings.clone(color_hex(c), a); editor_changed()}
		py = ny + 16 * s
		muted("Accent", px, py); py += 26 * s
		c2, changed2, ny2 := color_editor("accent", t.colors.accent, &e.hex[1], px, py, pw)
		if changed2 {e.draft.accent = strings.clone(color_hex(c2), a); editor_changed()}
		py = ny2
	case .Fonts:
		font_stepper :: proc(label, current: string, x: f32, y: ^f32, w: f32) -> (string, bool) {
			e := &app.editor
			muted(label, x, y^)
			index := -1
			for f, i in e.fonts {
				if strings.equal_fold(f, current) {index = i}
			}
			next := stepper(label, current, index, len(e.fonts), {x, y^ + 24 * ui.scale, w, 40 * ui.scale})
			y^ += 80 * ui.scale
			if next != index && next >= 0 {return e.fonts[next], true}
			return current, false
		}
		if f, ok := font_stepper("Body font", t.font_family, px, &py, pw); ok {e.draft.font.family = strings.clone(f, a); editor_changed()}
		if f, ok := font_stepper("Title font", t.title_family, px, &py, pw); ok {e.draft.font.title_family = strings.clone(f, a); editor_changed()}
		if f, ok := font_stepper("Log font", t.mono_family, px, &py, pw); ok {e.draft.font.mono_family = strings.clone(f, a); editor_changed()}
		sizes := [4]string{"Body size", "Title size", "Corner radius", "Spacing"}
		current := [4]int{int(t.font_size), int(t.title_size), int(style(.Button).radius), int(t.spacing)}
		lo := [4]int{10, 14, 0, 6}
		hi := [4]int{28, 48, 24, 24}
		for i in 0 ..< 4 {
			muted(concat({sizes[i], "  ·  ", itoa(current[i])}), px, py)
			v := slider(g, t, sizes[i], current[i], lo[i], hi[i], 1, {px, py + 22 * s, pw, 28 * s})
			if v != current[i] {
				switch i {
				case 0: e.draft.font.size = f32(v)
				case 1: e.draft.font.title_size = f32(v)
				case 2: e.draft.radius = f32(v)
				case 3: e.draft.spacing = f32(v)
				}
				editor_changed()
			}
			py += 64 * s
		}
	case .Color:
		name := COLOR_NAMES()[e.color_index]
		field := reflect.struct_field_by_name(Theme_Colors, name)
		current := (^Color)(uintptr(&t.colors) + field.offset)^
		muted(concat({"Colour `", name, "`", "  ·  overridden" if name in e.draft.colors else "  ·  derived"}), px, py)
		py += 30 * s
		c, changed, ny := color_editor(name, current, &e.hex[0], px, py, pw)
		if changed {e.draft.colors[strings.clone(name, a)] = strings.clone(color_hex(c), a); editor_changed()}
		py = ny + 8 * s
		if name in e.draft.colors && button(g, fonts, t, "Reset to derived", {px, py, 180 * s, 38 * s}) {
			delete_key(&e.draft.colors, name)
			editor_changed()
		}
	case .Slot:
		editor_slot_panel(px, &py, pw)
	}
	scroll_end(g, t, "editor-panel", area, py - poff - y + 20 * s)
}

editor_slot_panel :: proc(px: f32, py: ^f32, pw: f32) {
	g, t, fonts, s := &app.gfx, &app.theme, &app.fonts, ui.scale
	e := &app.editor
	a := editor_alloc()
	name := SLOT_NAMES[e.slot]
	st := style(e.slot)
	f := e.draft.slots[name]
	set :: proc(name: string, f: Slot_File) {
		app.editor.draft.slots[strings.clone(name, editor_alloc())] = f
		editor_changed()
	}

	muted(concat({"Slot `", name, "`", "  ·  customised" if name in e.draft.slots else ""}), px, py^)
	py^ += 28 * s
	// Preview of just this slot.
	preview := Rect{px, py^, pw, 64 * s}
	draw_slot(g, e.slot, preview, seed_of(name))
	draw_text(g, &fonts.body, "Preview", preview.x + 14 * s, preview.y + (preview.h - fonts.body.height) / 2, slot_text(e.slot))
	py^ += 80 * s

	channels := [3]string{"Fill", "Border", "Text"}
	e.channel = segmented(g, fonts, t, channels[:], e.channel, {px, py^, pw, 38 * s})
	py^ += 50 * s
	values := [3]Color{st.fill, st.border, st.text}
	c, changed, ny := color_editor(concat({name, channels[e.channel]}), values[e.channel], &e.hex[0], px, py^, pw)
	if changed {
		hex := strings.clone(color_hex(c), a)
		switch e.channel {
		case 0: f.fill = hex
		case 1: f.border = hex
		case 2: f.text = hex
		}
		set(name, f)
	}
	py^ = ny + 10 * s

	numbers := [4]string{"Border width", "Corner radius", "Effect strength", "Image opacity"}
	current := [4]int{int(st.border_width), int(st.radius), int(st.strength * 100), int((st.image_opacity if st.image != "" else 1) * 100)}
	hi := [4]int{8, 40, 100, 100}
	for i in 0 ..< 4 {
		muted(concat({numbers[i], "  ·  ", itoa(current[i])}), px, py^)
		v := slider(g, t, concat({name, numbers[i]}), current[i], 0, hi[i], 1, {px, py^ + 22 * s, pw, 28 * s})
		if v != current[i] {
			switch i {
			case 0: f.border_width = f32(v)
			case 1: f.radius = f32(v)
			case 2: f.strength = f32(v) / 100
			case 3: f.image_opacity = f32(v) / 100
			}
			set(name, f)
		}
		py^ += 60 * s
	}

	muted("Effect", px, py^)
	effects: [len(Effect)]string
	for n, i in EFFECT_NAMES {effects[int(i)] = n}
	chosen := segmented(g, fonts, t, effects[:], int(st.effect), {px, py^ + 24 * s, pw, 38 * s})
	if chosen != int(st.effect) {
		f.effect = strings.clone(effects[chosen], a)
		set(name, f)
	}
	py^ += 76 * s

	muted("Image (copied into the themes folder)", px, py^)
	shown := st.image if st.image != "" else "None"
	ir := Rect{px, py^ + 24 * s, pw - 250 * s, 40 * s}
	field_box(g, t, ir)
	draw_text(g, &fonts.body, fit_text(&fonts.body, shown, ir.w - 20 * s), ir.x + 12 * s, ir.y + (ir.h - fonts.body.height) / 2, t.colors.text)
	if button(g, fonts, t, "Choose...", {ir.x + ir.w + 10 * s, ir.y, 120 * s, 40 * s}) {
		if path, ok := file_dialog(false, "", "Images (*.png, *.jpg, *.webp)\x00*.png;*.jpg;*.jpeg;*.webp\x00", "png"); ok {
			base := filepath.base(path)
			target, _ := filepath.join({app.themes_dir, base}, context.temp_allocator)
			if target == path || win.CopyFileW(win.utf8_to_wstring(path, context.temp_allocator), win.utf8_to_wstring(target, context.temp_allocator), false) {
				f.image = strings.clone(base, a)
				if f.image_opacity == nil {f.image_opacity = 1}
				set(name, f)
			}
		}
	}
	if button(g, fonts, t, "Remove", {ir.x + ir.w + 140 * s, ir.y, 110 * s, 40 * s}) && st.image != "" {
		f.image = strings.clone("", a)
		set(name, f)
	}
	py^ += 84 * s
	if name in e.draft.slots && button(g, fonts, t, "Reset this slot", {px, py^, 180 * s, 38 * s}) {
		delete_key(&e.draft.slots, name)
		editor_changed()
	}
	py^ += 50 * s
}
