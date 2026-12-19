package ferro_ui

// Shared pieces of the renderer interface: the quad format every widget emits and the atlas layout.
// The Gfx struct itself is per-platform (gfx_windows.odin: Direct3D 11, gfx_darwin.odin: Metal), but both
// carry the same tail fields (alpha, offset_y, width, height, quads, clip) so the drawing code never cares.

Quad :: struct {
	rect:   [4]f32,
	uv:     [4]f32,
	color:  Color,
	bcolor: Color,
	params: [4]f32,
	clip:   [4]f32,
}

NO_CLIP :: [4]f32{-1e9, -1e9, 1e9, 1e9}

// The state of a framebuffer capture queued through gfx_capture_request, for the control socket's
// capture reply. Pending: queued or not yet consumable (no drawable); Done/Failed: the write completed.
Capture_Status :: enum {
	Pending,
	Done,
	Failed,
}

// Every quad goes through here so it picks up the current clip rectangle.
push_quad :: proc(g: ^Gfx, q: Quad) {
	q := q
	q.clip = g.clip
	if g.alpha < 1 {
		q.color.a *= g.alpha
		q.bcolor.a *= g.alpha
	}
	q.rect.y += g.offset_y
	append(&g.quads, q)
}

ICON_ATLAS :: 1024
IMAGE_ATLAS :: 2048
IMAGE_CELL :: 1024 // each theme image is scaled to fit one quadrant
IMAGE_SLOTS :: 4
THUMB_ATLAS :: 2048
THUMB_W :: 256
THUMB_H :: 144
SKIN_ATLAS :: 1024
SKIN_CELL :: 64
