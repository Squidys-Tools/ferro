package ferro_ui

import "core:math"
import "core:os"
import "core:path/filepath"
import stbtt "vendor:stb/truetype"

FIRST_CHAR :: 32
NUM_CHARS :: 224 // printable Latin-1
ATLAS_SIZE :: 1024
HALF :: ATLAS_SIZE / 2

Font :: struct {
	chars:    [NUM_CHARS]stbtt.bakedchar,
	ascent:   f32,
	height:   f32,
	y_offset: f32, // row in the shared atlas where this font was baked
}

Fonts :: struct {
	body:   Font,
	title:  Font,
	pixels: []u8,
}

// Absolute paths are used as-is; otherwise `themes\fonts` (fonts shipped with themes) wins over the system fonts.
font_path :: proc(name: string) -> string {
	if filepath.is_abs(name) {
		return name
	}
	if app.themes_dir != "" {
		bundled, _ := filepath.join({app.themes_dir, "fonts", name}, context.temp_allocator)
		if os.exists(bundled) {
			return bundled
		}
	}
	joined, _ := filepath.join({"C:\\Windows\\Fonts", name}, context.temp_allocator)
	return joined
}

@(private = "file")
bake :: proc(font: ^Font, file: string, size: f32, pixels: []u8, row: int) -> bool {
	data, err := os.read_entire_file(font_path(file), context.temp_allocator)
	if err != nil {
		return false
	}
	if stbtt.BakeFontBitmap(raw_data(data), 0, size, raw_data(pixels[row * ATLAS_SIZE:]), ATLAS_SIZE, HALF, FIRST_CHAR, NUM_CHARS, &font.chars[0]) <= 0 {
		return false
	}
	ascent, descent, gap: f32
	stbtt.GetScaledFontVMetrics(raw_data(data), 0, size, &ascent, &descent, &gap)
	font.ascent = math.round(ascent)
	font.height = math.round(ascent - descent)
	font.y_offset = f32(row)
	return true
}

// Bakes body and title fonts at the window's DPI into one 1024x1024 coverage atlas.
fonts_bake :: proc(theme: Theme, scale: f32) -> (fonts: Fonts, ok: bool) {
	fonts.pixels = make([]u8, ATLAS_SIZE * ATLAS_SIZE)
	body_ok := bake(&fonts.body, theme.font_family, theme.font_size * scale, fonts.pixels, 0) || bake(&fonts.body, DEFAULT_THEME.font_family, theme.font_size * scale, fonts.pixels, 0)
	title_ok := bake(&fonts.title, theme.title_family, theme.title_size * scale, fonts.pixels, HALF) || bake(&fonts.title, DEFAULT_THEME.title_family, theme.title_size * scale, fonts.pixels, HALF)
	if !body_ok || !title_ok {
		delete(fonts.pixels)
		return {}, false
	}
	return fonts, true
}

glyph_index :: proc(r: rune) -> int {
	return int(r) - FIRST_CHAR if r >= FIRST_CHAR && int(r) < FIRST_CHAR + NUM_CHARS else int('?') - FIRST_CHAR
}

text_width :: proc(font: ^Font, text: string) -> f32 {
	w: f32
	for r in text {
		w += font.chars[glyph_index(r)].xadvance
	}
	return w
}

// Draws `text` with its top at `y`; returns the advance width.
draw_text :: proc(g: ^Gfx, font: ^Font, text: string, x, y: f32, color: Color) -> f32 {
	pen := math.round(x)
	baseline := math.round(y) + font.ascent
	for r in text {
		b := font.chars[glyph_index(r)]
		w, h := f32(b.x1 - b.x0), f32(b.y1 - b.y0)
		if w > 0 && h > 0 {
			gx, gy := math.round(pen + b.xoff), baseline + b.yoff
			uv := [4]f32 {
				f32(b.x0) / ATLAS_SIZE,
				(f32(b.y0) + font.y_offset) / ATLAS_SIZE,
				f32(b.x1) / ATLAS_SIZE,
				(f32(b.y1) + font.y_offset) / ATLAS_SIZE,
			}
			push_quad(g, Quad{rect = {gx, gy, w, h}, uv = uv, color = color, params = {0, 0, 1, 0}})
		}
		pen += b.xadvance
	}
	return pen - x
}

// `text`, cut with "..." so it fits in `max_width`.
fit_text :: proc(font: ^Font, text: string, max_width: f32) -> string {
	if text_width(font, text) <= max_width {
		return text
	}
	dots := text_width(font, "...")
	w: f32
	for r, i in text {
		w += font.chars[glyph_index(r)].xadvance
		if w + dots > max_width {
			return concat({text[:i], "..."})
		}
	}
	return text
}
