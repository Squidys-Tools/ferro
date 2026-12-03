package ferro_ui

// Project icons. The core downloads, decodes and scales them to exactly the size they're drawn at; the UI keeps
// them in a GPU atlas keyed by URL. When the atlas fills up (or the GPU device is recreated) it starts over and
// icons are fetched again, from the core's disk cache.

import "core:encoding/base64"
import "core:math"
import "core:strings"

Icons :: struct {
	slots:   map[string]int, // url -> atlas slot, or -1 if it couldn't be loaded
	pending: map[string]bool,
	queue:   [dynamic]string,
	next:    int,
	cell:    int,
	store:   Store,
}

icon_cell :: proc() -> int {
	return clamp(int(math.round(44 * ui.scale)), 32, 96)
}

icons_reset :: proc() {
	clear(&app.icons.slots)
	clear(&app.icons.pending)
	clear(&app.icons.queue)
	store_reset(&app.icons.store)
	app.icons.next = 0
	app.icons.cell = icon_cell()
}

// Draws a project's icon at (x, y), or a pale placeholder while it loads. Unknown URLs are queued for fetching.
draw_icon :: proc(g: ^Gfx, url: string, x, y: f32) {
	cell := f32(app.icons.cell)
	t := &app.theme
	r := Rect{x, y, cell, cell}
	if slot, known := app.icons.slots[url]; known && slot >= 0 {
		per_row := ICON_ATLAS / app.icons.cell
		u0 := f32((slot % per_row) * app.icons.cell) / ICON_ATLAS
		v0 := f32((slot / per_row) * app.icons.cell) / ICON_ATLAS
		uv := [4]f32{u0, v0, u0 + cell / ICON_ATLAS, v0 + cell / ICON_ATLAS}
		saturation: f32 = 0 if t.decor.monochrome_icons else 1
		push_quad(g, Quad{rect = {r.x, r.y, r.w, r.h}, uv = uv, color = {1, 1, 1, 1}, params = {t.radius * ui.scale + 4 * ui.scale, 0, 6, saturation}})
		return
	}
	ink := t.colors.text
	ink.a = 0.06
	fill(g, r, ink, t.radius * ui.scale + 4 * ui.scale)
	if url != "" && url not_in app.icons.pending && url not_in app.icons.slots {
		key := strings.clone(url, store_allocator(&app.icons.store))
		app.icons.pending[key] = true
		append(&app.icons.queue, key)
	}
}

// Sends one request for every icon queued this frame.
icons_flush :: proc() {
	if len(app.icons.queue) == 0 {
		return
	}
	send(struct {
		op:   string,
		urls: []string,
		size: int,
	} {"get_icons", app.icons.queue[:], app.icons.cell})
	clear(&app.icons.queue)
}

on_icon :: proc(url: string, size: int, rgba64: string) {
	if size != app.icons.cell || url not_in app.icons.pending {
		return // requested before a reset or a DPI change
	}
	key := strings.clone(url, store_allocator(&app.icons.store))
	delete_key(&app.icons.pending, url)
	pixels, err := base64.decode(rgba64, allocator = context.temp_allocator)
	if err != nil || len(pixels) != size * size * 4 {
		app.icons.slots[key] = -1
		return
	}
	capacity := (ICON_ATLAS / size) * (ICON_ATLAS / size)
	if app.icons.next >= capacity {
		icons_reset()
		return
	}
	gfx_icon_upload(&app.gfx, app.icons.next, size, pixels)
	app.icons.slots[key] = app.icons.next
	app.icons.next += 1
}
