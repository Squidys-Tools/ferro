package ferro_ui

// Theme background images. A slot style names a file in the themes folder; the core decodes it (scaled to fit one
// quadrant of the image atlas) and the UI draws it cover-fit over the slot's fill. Up to IMAGE_SLOTS distinct
// images per theme.

import "core:encoding/base64"
import "core:path/filepath"
import "core:strings"

Theme_Image :: struct {
	slot:          int, // atlas quadrant, -1 while loading or if it failed
	width, height: int,
	request:       u64,
}

Images :: struct {
	files: map[string]Theme_Image, // file name -> state
	next:  int,
	store: Store,
}

images_reset :: proc() {
	clear(&app.images.files)
	store_reset(&app.images.store)
	app.images.next = 0
}

// Draws `name` cover-fit into `r`, requesting it from the core the first time it's seen.
draw_image :: proc(g: ^Gfx, name: string, r: Rect, radius, opacity: f32) {
	if name == "" || app.themes_dir == "" {
		return
	}
	img, known := app.images.files[name]
	if !known {
		if app.images.next >= IMAGE_SLOTS {
			return
		}
		key := strings.clone(name, store_allocator(&app.images.store))
		path, _ := filepath.join({app.themes_dir, name}, context.temp_allocator)
		request := send(struct {
			op, path: string,
			max_size: int,
		} {"decode_image", path, IMAGE_CELL})
		app.images.files[key] = {slot = -1, request = request}
		return
	}
	if img.slot < 0 || img.width == 0 || img.height == 0 {
		return
	}
	// Cover: crop the image so it fills the rect without stretching.
	iw, ih := f32(img.width), f32(img.height)
	scale := max(r.w / iw, r.h / ih)
	vw, vh := r.w / scale, r.h / scale
	x0, y0 := (iw - vw) / 2, (ih - vh) / 2
	ox, oy := f32((img.slot % 2) * IMAGE_CELL), f32((img.slot / 2) * IMAGE_CELL)
	uv := [4]f32{(ox + x0) / IMAGE_ATLAS, (oy + y0) / IMAGE_ATLAS, (ox + x0 + vw) / IMAGE_ATLAS, (oy + y0 + vh) / IMAGE_ATLAS}
	push_quad(g, Quad{rect = {r.x, r.y, r.w, r.h}, uv = uv, color = {1, 1, 1, opacity}, params = {radius, 0, 7, 0}})
}

on_image :: proc(request: u64, width, height: int, rgba64: string) {
	for name, &img in app.images.files {
		if img.request != request {continue}
		pixels, err := base64.decode(rgba64, allocator = context.temp_allocator)
		if err != nil || len(pixels) != width * height * 4 || app.images.next >= IMAGE_SLOTS {
			return
		}
		img.slot = app.images.next
		img.width, img.height = width, height
		app.images.next += 1
		gfx_image_upload(&app.gfx, img.slot, width, height, pixels)
		_ = name
		return
	}
}
