// ferro Metal spike demo: rebuilds a ferro-like scene with every shader mode, using the real
// ferro-dark theme values and ferro's quad/instance pipeline. Run:
//   odin run . -out:spike-metal-demo            (interactive)
//   odin run . -out:spike-metal-demo -- --bench (10k-quad benchmark at startup)
//   odin run . -out:spike-metal-demo -- --frames 5   (render 5 frames then exit, for screenshots)
package gfx_spike

import "core:fmt"
import "core:math"
import "core:os"
import "core:slice"
import "core:strconv"
import "core:time"
import NS "vendor:darwin/AppKit"
import MTL "vendor:darwin/Metal"
import CA "vendor:darwin/QuartzCore"

// ferro-dark palette, copied from ui/theme.odin (derive_colors with DEFAULT_CANVAS/DEFAULT_ACCENT).
mixc :: proc(a, b: Color, t: f32) -> Color {
	return a + (b - a) * t
}
WHITE :: Color{1, 1, 1, 1}
BLACK :: Color{0, 0, 0, 1}
CANVAS :: Color{0.063, 0.067, 0.075, 1}
ACCENT :: Color{0.333, 0.502, 1.000, 1}

Palette :: struct {
	canvas, surface, surface_hover, border, track, text, text_muted, accent, accent_hover: Color,
}

make_palette :: proc() -> (p: Palette) {
	p.canvas = CANVAS
	p.surface = mixc(CANVAS, WHITE, 0.055)
	p.surface_hover = mixc(CANVAS, WHITE, 0.095)
	p.border = mixc(CANVAS, WHITE, 0.13)
	p.track = mixc(CANVAS, WHITE, 0.10)
	p.text = mixc(WHITE, CANVAS, 0.08)
	p.text_muted = mixc(WHITE, CANVAS, 0.45)
	p.accent = ACCENT
	p.accent_hover = mixc(ACCENT, WHITE, 0.12)
	return
}

g: Gfx
fonts: Fonts
scale: f32

fill :: proc(g: ^Gfx, r: [4]f32, color: Color, radius: f32 = 0) {
	push_quad(g, Quad{rect = r, color = color, params = {radius, 0, 0, 0}})
}

outline :: proc(g: ^Gfx, r: [4]f32, color, border: Color, radius, width: f32) {
	push_quad(g, Quad{rect = r, color = color, bcolor = border, params = {radius, width, 0, 0}})
}

set_clip :: proc(g: ^Gfx, x0, y0, x1, y1: f32) {
	g.clip = {x0, y0, x1, y1}
}

clear_clip :: proc(g: ^Gfx) {
	g.clip = NO_CLIP
}

// Procedurally generated texture content for the atlases (no PNG decoding needed in the spike).

fill_icon_cell :: proc(slot: int, cell: int) {
	rgba := make([]u8, cell * cell * 4, context.temp_allocator)
	hue := f32(slot) * 0.23
	for y in 0 ..< cell {
		for x in 0 ..< cell {
			i := (y * cell + x) * 4
			// colored diagonal gradient with a dark border ring — easy to judge greyscale against
			t := f32(x + y) / f32(2 * cell)
			edge := x < 4 || y < 4 || x >= cell - 4 || y >= cell - 4
			rgba[i + 0] = u8(255 * clamp((math.sin(hue * 6.28) * 0.5 + 0.5) * (0.4 + 0.6 * t), 0, 1))
			rgba[i + 1] = u8(255 * clamp((math.sin(hue * 6.28 + 2.1) * 0.5 + 0.5) * (0.4 + 0.6 * t), 0, 1))
			rgba[i + 2] = u8(255 * clamp((math.sin(hue * 6.28 + 4.2) * 0.5 + 0.5) * (0.4 + 0.6 * t), 0, 1))
			rgba[i + 3] = 255
			if edge {
				rgba[i + 0] = 30
				rgba[i + 1] = 30
				rgba[i + 2] = 34
			}
		}
	}
	gfx_icon_upload(&g, slot, cell, rgba)
}

fill_thumb_cell :: proc(slot: int) {
	w, h := THUMB_W, THUMB_H
	rgba := make([]u8, w * h * 4, context.temp_allocator)
	for y in 0 ..< h {
		for x in 0 ..< w {
			i := (y * w + x) * 4
			// fake minecraft-ish world screenshot: sky gradient, blocky "terrain" in the lower half
			fy, fx := f32(y) / f32(h), f32(x) / f32(w)
			sky_r := 0.35 + 0.1 * fy
			sky_g := 0.55 + 0.05 * fy
			sky_b := 0.95
			r, gg, b := sky_r, sky_g, sky_b
			if fy > 0.55 {
				block := (int(fx * 16) + int(fy * 16)) % 2
				gr := 0.25 + 0.15 * f32(block)
				r, gg, b = 0.2, gr + 0.2, 0.12
				if (int(fx*16)*7+int(fy*16)*13+slot) % 5 == 0 {
					r, gg, b = 0.45, 0.32, 0.2 // dirt
				}
			}
			rgba[i + 0] = u8(255 * clamp(r, 0, 1))
			rgba[i + 1] = u8(255 * clamp(gg, 0, 1))
			rgba[i + 2] = u8(255 * clamp(b, 0, 1))
			rgba[i + 3] = 255
		}
	}
	gfx_thumb_upload(&g, slot, w, h, rgba)
}

fill_skin_cell :: proc(slot: int) {
	cell := SKIN_CELL
	rgba := make([]u8, cell * cell * 4, context.temp_allocator)
	for y in 0 ..< cell {
		for x in 0 ..< cell {
			i := (y * cell + x) * 4
			// chunky 8x8 "pixel art" so nearest-neighbour sampling is obvious
			px, py := x / 8, y / 8
			v := (px*3 + py*5 + slot*7) % 6
			colors := [6][3]u8{{220, 170, 130}, {60, 90, 170}, {30, 30, 34}, {90, 140, 60}, {170, 60, 60}, {200, 200, 205}}
			c := colors[v]
			rgba[i + 0] = c[0]
			rgba[i + 1] = c[1]
			rgba[i + 2] = c[2]
			rgba[i + 3] = 255
		}
	}
	gfx_skin_upload(&g, slot, cell, cell, rgba)
}

fill_image_quadrant :: proc(slot: int) {
	w, h := 640, 360
	rgba := make([]u8, w * h * 4, context.temp_allocator)
	for y in 0 ..< h {
		for x in 0 ..< w {
			i := (y * w + x) * 4
			fy, fx := f32(y) / f32(h), f32(x) / f32(w)
			// dusk gradient photo stand-in
			r := 0.9 - 0.6 * fy + 0.1 * math.sin(fx * 20)
			gg := 0.5 - 0.25 * fy
			b := 0.35 + 0.3 * fy
			rgba[i + 0] = u8(255 * clamp(r, 0, 1))
			rgba[i + 1] = u8(255 * clamp(gg, 0, 1))
			rgba[i + 2] = u8(255 * clamp(b, 0, 1))
			rgba[i + 3] = 255
		}
	}
	gfx_image_upload(&g, slot, w, h, rgba)
}

// The ferro-like demo scene. Layout uses logical points * backing scale, exactly like ferro's
// ui.scale handling on Windows: EVERYTHING is physical pixels in the shader.
build_scene :: proc() {
	p := make_palette()
	s := scale
	sw := f32(g.width)
	sh := f32(g.height)
	// background canvas
	fill(&g, {0, 0, sw, sh}, p.canvas)

	pad := 24 * s

	// ---- top bar ----
	topbar_h := 52 * s
	fill(&g, {0, 0, sw, topbar_h}, mixc(p.canvas, BLACK, 0.25))
	enso_quad := [4]f32{pad, 8 * s, 34 * s, 34 * s}
	push_quad(&g, Quad{rect = enso_quad, uv = {3.7, 0, 0, 0}, color = p.accent, params = {0, 0, 4, 0}})
	draw_text(&g, &fonts, &fonts.title, "ferro", pad + 44 * s, 14 * s, p.text)
	nav_x := sw / 2 - 160 * s
	for label, i in ([]string{"Home", "Instances", "Browse", "Settings"}) {
		w := text_width(&fonts.body, label)
		color := p.text if i == 0 else p.text_muted
		draw_text(&g, &fonts, &fonts.body, label, nav_x, (topbar_h - fonts.body.height) / 2, color)
		if i == 0 {
			fill(&g, {nav_x, topbar_h - 3 * s, w, 2 * s}, p.accent)
		}
		nav_x += w + 36 * s
	}
	// window control circles top-right (traffic light style — appropriate here!)
	tl_colors := [3]Color{{1, 0.37, 0.34, 1}, {1, 0.75, 0.18, 1}, {0.18, 0.78, 0.25, 1}}
	for c, i in tl_colors {
		fill(&g, {sw - 78 * s + f32(i) * 24 * s, (topbar_h - 14 * s) / 2, 12 * s, 12 * s}, c, 99)
	}

	y := topbar_h + 16 * s

	// ---- hero: gradient + procedural effects + hero text ----
	hero := [4]f32{pad, y, sw - 2 * pad, 168 * s}
	push_quad(&g, Quad{rect = hero, color = mixc(p.canvas, p.accent, 0.16), bcolor = p.canvas, params = {10 * s, 0, 8, 0}})
	// ink-wash mountains in the hero's lower half (mode 5)
	push_quad(&g, Quad{rect = {hero.x, hero.y + hero.w * 0 + 70 * s, hero.z, 98 * s}, uv = {3.7, 1.6, 0, 0}, color = {0.55, 0.62, 0.85, 0.55}, params = {0, 0, 5, 0}})
	// brush strokes (mode 3)
	push_quad(&g, Quad{rect = {hero.x + 24 * s, hero.y + 20 * s, 180 * s, 22 * s}, uv = {8.2, 0, 0, 0}, color = p.accent, params = {0, 0, 3, 0}})
	push_quad(&g, Quad{rect = {hero.x + 30 * s, hero.y + 46 * s, 130 * s, 14 * s}, uv = {14.9, 0, 0, 0}, color = p.text_muted, params = {0, 0, 3, 0}})
	// paper patch (mode 2)
	push_quad(&g, Quad{rect = {hero.x + hero.z - 220 * s, hero.y + 20 * s, 190 * s, 60 * s}, color = mixc(p.canvas, WHITE, 0.8), params = {0, 0, 2, 1}})
	draw_text(&g, &fonts, &fonts.hero, "Survival Plus", hero.x + 230 * s, hero.y + 34 * s, p.text)
	draw_text(&g, &fonts, &fonts.body, "Fabric 1.21.4 — 214 hours played", hero.x + 234 * s, hero.y + 34 * s + fonts.hero.height + 8 * s, p.text_muted)

	y += 168 * s + 16 * s

	// ---- text quality block: several faces/sizes on panel, plus text over color ----
	panel := [4]f32{pad, y, 560 * s, 190 * s}
	outline(&g, panel, mixc(p.canvas, WHITE, 0.04), p.border, 10 * s, 1 * s)
	tx := panel.x + 18 * s
	ty := panel.y + 14 * s
	draw_text(&g, &fonts, &fonts.title, "The quick brown fox jumps over the lazy dog", tx, ty, p.text)
	ty += fonts.title.height + 8 * s
	draw_text(&g, &fonts, &fonts.body, "The quick brown fox jumps over the lazy dog 0123456789", tx, ty, p.text)
	ty += fonts.body.height + 6 * s
	draw_text(&g, &fonts, &fonts.strong, "Strong labels read heavier than body text", tx, ty, p.text)
	ty += fonts.strong.height + 6 * s
	draw_text(&g, &fonts, &fonts.body, "Muted: Sodium, Iris, Fabric API, Lithium, Mod Menu", tx, ty, p.text_muted)
	ty += fonts.body.height + 6 * s
	draw_text(&g, &fonts, &fonts.mono, "[12:00:01] [Render thread/INFO] Loading 42 mods", tx, ty, p.text)
	ty += fonts.mono.height + 6 * s
	// white and black text on saturated accent, to judge gamma-space blending
	fill(&g, {tx, ty + 8 * s, 240 * s, fonts.body.height + 8 * s}, p.accent, 6 * s)
	draw_text(&g, &fonts, &fonts.body, "white text on accent", tx + 8 * s, ty + 12 * s, WHITE)
	draw_text(&g, &fonts, &fonts.body, "black text on accent", tx + 256 * s, ty + 12 * s, BLACK)

	// ---- right column: cards with atlas content ----
	rx := pad + 560 * s + 16 * s
	rw := sw - rx - pad
	card_h := 88 * s
	cell := int(44 * s)
	fill_icon_cell(0, cell)
	fill_icon_cell(1, cell)
	fill_icon_cell(2, cell)
	card := [4]f32{rx, y, rw, card_h}
	outline(&g, card, p.surface, p.border, 10 * s, 1 * s)
	// icon atlas image, saturated (mode 6, params.w = 1)
	per_row := ICON_ATLAS / cell
	icon_uv :: proc(slot, cell: int) -> [4]f32 {
		pr := ICON_ATLAS / cell
		u0 := f32((slot % pr) * cell) / ICON_ATLAS
		v0 := f32((slot / pr) * cell) / ICON_ATLAS
		return {u0, v0, u0 + f32(cell) / ICON_ATLAS, v0 + f32(cell) / ICON_ATLAS}
	}
	is := 56 * s
	push_quad(&g, Quad{rect = {card.x + 16 * s, card.y + (card.w * 0 + card_h - is) / 2, is, is}, uv = icon_uv(0, cell), color = WHITE, params = {8 * s, 0, 6, 1}})
	draw_text(&g, &fonts, &fonts.strong, "Sodium", card.x + 16 * s + is + 14 * s, card.y + 18 * s, p.text)
	draw_text(&g, &fonts, &fonts.body, "by caffeinemc — 26.7M downloads", card.x + 16 * s + is + 14 * s, card.y + 18 * s + fonts.strong.height + 4 * s, p.text_muted)
	// greyscale variant of the same icon (mode 6, params.w = 0)
	push_quad(&g, Quad{rect = {card.x + card.z - is - 16 * s, card.y + (card_h - is) / 2, is, is}, uv = icon_uv(1, cell), color = WHITE, params = {8 * s, 0, 6, 0}})

	y += card_h + 16 * s

	// thumbnails (mode 9) + skin previews (mode 10, nearest) + theme image (mode 7)
	fill_thumb_cell(0)
	fill_skin_cell(0)
	fill_image_quadrant(0)
	thw, thh := 192 * s, 108 * s
	push_quad(&g, Quad{rect = {rx, y, thw, thh}, uv = {0, 0, f32(THUMB_W) / THUMB_ATLAS, f32(THUMB_H) / THUMB_ATLAS}, color = WHITE, params = {8 * s, 0, 9, 0}})
	sk := 96 * s
	suv := f32(SKIN_CELL) / SKIN_ATLAS
	push_quad(&g, Quad{rect = {rx + thw + 16 * s, y, sk, thh}, uv = {0, 0, suv, suv}, color = WHITE, params = {0, 0, 10, 0}})
	imw := rw - thw - sk - 32 * s
	iw, ih := f32(640), f32(360)
	cover_scale := max(imw / iw, thh / ih)
	vw, vh := imw / cover_scale, thh / cover_scale
	x0, y0 := (iw - vw) / 2, (ih - vh) / 2
	push_quad(&g, Quad{rect = {rx + thw + sk + 32 * s, y, imw, thh}, uv = {x0 / IMAGE_ATLAS, y0 / IMAGE_ATLAS, (x0 + vw) / IMAGE_ATLAS, (y0 + vh) / IMAGE_ATLAS}, color = WHITE, params = {8 * s, 0, 7, 0}})

	y += thh + 16 * s

	// ---- clipping demo: a scrolled list inside a clip rect ----
	list := [4]f32{pad, y, 560 * s, 150 * s}
	outline(&g, list, mixc(p.canvas, BLACK, 0.3), p.border, 8 * s, 1 * s)
	set_clip(&g, list.x + 1 * s, list.y + 1 * s, list.x + list.z - 1 * s, list.y + list.w - 1 * s)
	row_h := 34 * s
	scroll_off := -47 * s // pretend the user scrolled 47pt down
	for i in 0 ..< 8 {
		ry := list.y + 6 * s + f32(i) * row_h + scroll_off
		if i % 2 == 0 {
			fill(&g, {list.x + 6 * s, ry, list.z - 12 * s, row_h - 4 * s}, p.surface, 6 * s)
		}
		label := fmt.tprintf("%d. %-18s v1.%d.%d — enabled", i + 1, mod_names[i], (i * 3 + 1) % 9, i)
		draw_text(&g, &fonts, &fonts.body, label, list.x + 14 * s, ry + (row_h - 4 * s - fonts.body.height) / 2, p.text if i % 2 == 0 else p.text_muted)
		glyph(&g, &fonts, .Check, list.x + list.z - 30 * s, ry + (row_h - 4 * s) / 2, {0.29, 0.87, 0.5, 1})
	}
	clear_clip(&g)
	draw_text(&g, &fonts, &fonts.body, "scrolled list — rows cut exactly at the clip rect", list.x + 14 * s, list.y + list.w + 6 * s, p.text_muted)

	// ---- alpha fade demo: same tiles at alpha 1.0 vs 0.45 ----
	ay := list.y
	ax := rx
	fill(&g, {ax, ay, 150 * s, 60 * s}, p.accent, 8 * s)
	draw_text(&g, &fonts, &fonts.body, "alpha 1.0", ax + 10 * s, ay + 20 * s, WHITE)
	g.alpha = 0.45
	fill(&g, {ax + 170 * s, ay, 150 * s, 60 * s}, p.accent, 8 * s)
	draw_text(&g, &fonts, &fonts.body, "alpha 0.45", ax + 180 * s, ay + 20 * s, WHITE)
	push_quad(&g, Quad{rect = {ax + 340 * s, ay, 56 * s, 56 * s}, uv = icon_uv(2, cell), color = WHITE, params = {8 * s, 0, 6, 1}})
	g.alpha = 1
	draw_text(&g, &fonts, &fonts.body, "page-transition fade (Gfx.alpha multiplies every quad)", ax, ay + 68 * s, p.text_muted)

	// ---- font glyph icons row (mode 1 glyphs from the icon font) ----
	gy := ay + 96 * s
	for icon, i in ([]Demo_Icon{.Home, .Settings, .Folder, .Play, .Search, .Refresh, .Warning, .Copy, .Logs}) {
		glyph(&g, &fonts, icon, ax + 16 * s + f32(i) * 40 * s, gy + 12 * s, p.text)
	}
	draw_text(&g, &fonts, &fonts.body, "hugeicons font glyphs", ax, gy + 30 * s, p.text_muted)
}

// 10k-quad benchmark: same shader, worst-ish mix of modes.
benchmark :: proc() {
	p := make_palette()
	count := 10000
	frames := 60
	rng_state := u64(12345)
	rand :: proc(state: ^u64) -> f32 {
		state^ = state^ * 6364136223846793005 + 1442695040888963407
		return f32(state^ >> 33) / f32(1 << 31)
	}
	times := make([dynamic][2]f64, context.temp_allocator)
	for f in 0 ..< frames {
		state := rng_state
		for i in 0 ..< count {
			x := rand(&state) * f32(g.width)
			y := rand(&state) * f32(g.height)
			w := 4 + rand(&state) * 120
			h := 4 + rand(&state) * 60
			mode := f32(i % 3) // rounded rects, gradients, glyphs
			push_quad(&g, Quad{
				rect   = {x, y, w, h},
				color  = {rand(&state), rand(&state), rand(&state), 0.5 + 0.5 * rand(&state)},
				bcolor = p.accent,
				params = {8, 1 if mode == 0 else 0, 8 if mode == 2 else mode, 0.5},
			})
		}
		// only time after the first (warmup) frame
		cpu, gpu := gfx_frame_timed(&g, p.canvas)
		if f > 0 {
			append(&times, [2]f64{cpu, gpu})
		}
	}
	sum_cpu, sum_gpu, max_cpu, max_gpu: f64
	for t in times {
		sum_cpu += t[0]
		sum_gpu += t[1]
		max_cpu = max(max_cpu, t[0])
		max_gpu = max(max_gpu, t[1])
	}
	n := f64(len(times))
	fmt.printfln("BENCH 10k quads x %d frames: cpu(wait+submit) avg %.2f ms max %.2f ms | gpu avg %.2f ms max %.2f ms", len(times), sum_cpu / n, max_cpu, sum_gpu / n, max_gpu)
}

mod_names := [?]string{"sodium", "iris", "fabric-api", "lithium", "modmenu", "appleskin", "jei", "ferrite-core"}

main :: proc() {
	if !window_open(1240, 860) {
		fmt.eprintln("failed to open window")
		os.exit(1)
	}
	bw, bh, bscale := window_backing_size()
	fmt.printfln("window: backing scale %.1f, backing size %dx%d", bscale, bw, bh)
	if !gfx_init(&g, ctx.layer) {
		fmt.eprintln("gfx_init failed")
		os.exit(1)
	}
	scale = f32(bscale)
	gfx_resize(&g, bw, bh)

	fonts_ok: bool
	fonts, fonts_ok = fonts_bake(scale)
	if !fonts_ok {
		fmt.eprintln("font bake failed")
		os.exit(1)
	}
	gfx_set_atlas(&g, fonts.pixels, u32(fonts.atlas_size), u32(fonts.atlas_size))
	fmt.printfln("fonts: baked at scale %.1f into a %dpx atlas", scale, fonts.atlas_size)

	cs_nil = slice.contains(os.args[1:], "--cs-nil")
	resize_test := slice.contains(os.args[1:], "--resize-test")
	bench := slice.contains(os.args[1:], "--bench")
	force_scale2 := slice.contains(os.args[1:], "--scale2")
	png_path := ""
	wshot_path := ""
	max_frames := -1
	for i := 1; i < len(os.args) - 1; i += 1 {
		if os.args[i] == "--frames" {
			max_frames = strconv.atoi(os.args[i + 1])
		}
		if os.args[i] == "--png" {
			png_path = os.args[i + 1]
		}
		if os.args[i] == "--wshot" {
			wshot_path = os.args[i + 1]
		}
	}
	if force_scale2 {
		// Experiment: does a forced contentsScale=2 render high-res on retina even in an
		// unbundled binary whose backingScaleFactor reports 1.0?
		forced_scale = 2
		scale = 2
		delete(fonts.pixels)
		if nf, ok := fonts_bake(scale); ok {
			fonts = nf
			gfx_set_atlas(&g, fonts.pixels, u32(fonts.atlas_size), u32(fonts.atlas_size))
		}
		bw2, bh2, sc2 := window_backing_size()
		gfx_resize(&g, bw2, bh2)
		ctx.width, ctx.height, ctx.scale = bw2, bh2, sc2
		ctx.layer->setContentsScale(2)
	}

	if bench {
		fmt.println("running 10k-quad benchmark...")
		benchmark()
	}

	p := make_palette()
	frames_rendered := 0
	for window_pump(0.5) {
		if ctx.dirty {
			ctx.dirty = false
			if gfx_resize(&g, ctx.width, ctx.height) {
				if f32(ctx.scale) != scale {
					// backing scale changed (moved to another display): rebake like ferro does on WM_DPICHANGED
					scale = f32(ctx.scale)
					delete(fonts.pixels)
					if nf, ok := fonts_bake(scale); ok {
						fonts = nf
						gfx_set_atlas(&g, fonts.pixels, u32(fonts.atlas_size), u32(fonts.atlas_size))
					}
				}
			}
			build_scene()
			if png_path != "" && (!resize_test && frames_rendered == 0 || resize_test && frames_rendered == 1) {
				if gfx_frame_dump_png(&g, p.canvas, png_path) {
					fmt.printfln("wrote framebuffer dump to %s", png_path)
				} else {
					fmt.eprintln("framebuffer dump failed")
				}
			} else {
				gfx_frame(&g, p.canvas)
			}
			frames_rendered += 1
			if wshot_path != "" && frames_rendered == 1 {
				ctx.dirty = true // keep presenting so the capture catches a live frame
			}
			if max_frames >= 0 && frames_rendered >= max_frames {
				break
			}
		}
		if png_path != "" && frames_rendered >= (2 if resize_test else 1) {
			break // dump written: enough for a headless capture
		}
		if resize_test && frames_rendered == 1 {
			// Live-resize validation: resize the window programmatically, then keep rendering.
			// The png dump (written when png_path is set) must come out at the NEW drawable size.
			frame := ctx.window->frame()
			frame.size.width += 160
			frame.size.height += 90
			ctx.window->setFrame(frame, true)
			ctx.dirty = true
		}
		if wshot_path != "" && frames_rendered >= 2 {
			// frame 2 presented: capture the composited window now
			if capture_own_window(wshot_path) {
				fmt.printfln("wrote window capture to %s", wshot_path)
			}
			break
		}
	}
	fmt.printfln("rendered %d frames, exiting", frames_rendered)
}
