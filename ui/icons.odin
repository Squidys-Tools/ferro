package ferro_ui

// Project icons. The core downloads, decodes and scales them to exactly the size they're drawn at; the UI keeps
// them in a GPU atlas keyed by URL. When the atlas fills up (or the GPU device is recreated) it starts over and
// icons are fetched again, from the core's disk cache.

import "core:encoding/base64"
import "core:image/png"
import "core:math"
import "core:strings"

Icons :: struct {
	slots:   map[string]int, // url -> atlas slot, or -1 if it couldn't be loaded
	pending: map[string]bool,
	queue:   [dynamic]string,
	next:    int,
	cell:    int,
	store:   Store,
	logo_px: int, // size of the logo currently in the atlas under LOGO_KEY
}

// The ferro app icon, pre-rendered by scripts/generate_icon.py at the sizes the top bar draws it (28 px x the
// display scale), so it is never resampled. It lives in the icon atlas like a project icon.
LOGO_KEY :: "ferro:logo"
LOGO_SIZE :: 28
Logo_Png :: struct {
	size: int,
	data: []u8,
}
LOGO_PNGS := [?]Logo_Png {
	{28, #load("assets/logo/28.png")},
	{35, #load("assets/logo/35.png")},
	{42, #load("assets/logo/42.png")},
	{49, #load("assets/logo/49.png")},
	{56, #load("assets/logo/56.png")},
	{63, #load("assets/logo/63.png")},
	{70, #load("assets/logo/70.png")},
	{84, #load("assets/logo/84.png")},
}

// Draws the app icon with its left edge at x, centred on cy. Returns its width (0 if it couldn't be decoded).
draw_logo :: proc(g: ^Gfx, x, cy: f32) -> f32 {
	want := int(math.round(LOGO_SIZE * ui.scale))
	pick := LOGO_PNGS[0]
	for p in LOGO_PNGS {
		if p.size <= want {pick = p}
	}
	cell := app.icons.cell
	if pick.size > cell {
		return 0
	}
	slot, known := app.icons.slots[LOGO_KEY]
	if !known || app.icons.logo_px != pick.size {
		if !known {
			if app.icons.next >= (ICON_ATLAS / cell) * (ICON_ATLAS / cell) {
				icons_reset()
			}
			slot = app.icons.next
			app.icons.next += 1
			app.icons.slots[LOGO_KEY] = slot
		}
		app.icons.logo_px = 0
		img, err := png.load_from_bytes(pick.data, {.alpha_add_if_missing}, context.temp_allocator)
		if err != nil || img.channels != 4 || img.depth != 8 || img.width != pick.size || img.height != pick.size {
			return 0
		}
		src := img.pixels[:]
		padded := make([]u8, cell * cell * 4, context.temp_allocator)
		for row in 0 ..< pick.size {
			copy(padded[row * cell * 4:][:pick.size * 4], src[row * pick.size * 4:][:pick.size * 4])
		}
		gfx_icon_upload(g, slot, cell, padded)
		app.icons.logo_px = pick.size
	}
	px := f32(pick.size)
	per_row := ICON_ATLAS / cell
	u0 := f32((slot % per_row) * cell) / ICON_ATLAS
	v0 := f32((slot / per_row) * cell) / ICON_ATLAS
	uv := [4]f32{u0, v0, u0 + px / ICON_ATLAS, v0 + px / ICON_ATLAS}
	r := Rect{math.round(x), math.round(cy - px / 2), px, px}
	push_quad(g, Quad{rect = {r.x, r.y, r.w, r.h}, uv = uv, color = {1, 1, 1, 1}, params = {0, 0, 6, 1}})
	return px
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
	app.icons.logo_px = 0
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
		st := style(.Icon)
		saturation: f32 = 0 if st.effect == .Greyscale else 1
		push_quad(g, Quad{rect = {r.x, r.y, r.w, r.h}, uv = uv, color = {1, 1, 1, 1}, params = {st.radius * ui.scale, 0, 6, saturation}})
		return
	}
	fill(g, r, t.colors.surface, style(.Icon).radius * ui.scale)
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
