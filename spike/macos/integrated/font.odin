// Font atlas baking for the spike, adapted from ferro's ui/font.odin. The packing code is
// platform-neutral (stb_truetype + system font files) and copies over unchanged; only the font
// file lookup differs (macOS font paths instead of C:\Windows\Fonts).
//
// KEY DIFFERENCE FROM WINDOWS: body fonts on macOS are .ttc COLLECTIONS (Helvetica.ttc, Menlo.ttc)
// or single-face .ttf (SFNS.ttf). stb_truetype's PackFontRange font_index parameter is the TTC
// face index, so .ttc faces work fine — but you must know which index is which face, or ship a
// .ttf. SFNS.ttf (the system font) is a single plain TrueType at index 0.
package integrated

import "core:c"
import "core:math"
import "core:path/filepath"
import "core:os"
import stbtt "vendor:stb/truetype"

FIRST_CHAR :: 32
NUM_CHARS :: 224 // printable Latin-1
HERO_CHARS :: 95 // ASCII only for the hero title

Font :: struct {
	chars:  [NUM_CHARS]stbtt.packedchar,
	count:  int,
	ascent: f32,
	height: f32,
}

HUGEICONS_TTF := #load("assets/hugeicons.ttf")

// The icon subset used by the demo; same codepoints as ferro's generated ui/icon_set.odin.
Demo_Icon :: enum {
	Home,
	Settings,
	Folder,
	Play,
	Search,
	Check,
	Warning,
	Copy,
	Logs,
	Refresh,
	Minimize,
	Maximize,
	Restore,
	Close,
}

// Copied verbatim from ferro's ui/icon_set.odin (scripts/hugeicons.py output).
DEMO_ICON_CODEPOINTS := [Demo_Icon]rune {
	.Home     = 0xF1E31,
	.Settings = 0xF257F,
	.Folder   = 0xF1D01,
	.Play     = 0xF2348,
	.Search   = 0xF2546,
	.Check    = 0xF282C, // tick-02
	.Warning  = 0xF1584, // alert-circle
	.Copy     = 0xF1A76, // copy-02
	.Logs     = 0xF1C6B, // file-02
	.Refresh  = 0xF244E,
	.Minimize = 0xF2139,
	.Maximize = 0xF26C5,
	.Restore  = 0xF1A75,
	.Close    = 0xF18BC,
}

Fonts :: struct {
	body:       Font,
	strong:     Font,
	mono:       Font,
	title:      Font,
	hero:       Font,
	icons:      [2][Demo_Icon]stbtt.packedchar,
	icons_ok:   bool,
	pixels:     []u8,
	atlas_size: int,
}

// macOS font lookup: .ttc faces use (path, face index).
macos_font :: proc(name: string) -> string {
	joined, _ := filepath.join({"/System/Library/Fonts", name}, context.temp_allocator)
	if os.exists(joined) {
		return joined
	}
	supplemental, _ := filepath.join({"/System/Library/Fonts/Supplemental", name}, context.temp_allocator)
	if os.exists(supplemental) {
		return supplemental
	}
	return joined // missing: pack_font falls back
}

@(private = "file")
font_data :: proc(file, fallback: string) -> []u8 {
	for name in ([]string{file, fallback}) {
		data, err := os.read_entire_file(macos_font(name), context.temp_allocator)
		if err != nil {
			continue
		}
		info: stbtt.fontinfo
		if stbtt.InitFont(&info, raw_data(data), stbtt.GetFontOffsetForIndex(raw_data(data), 0)) {
			return data
		}
	}
	return nil
}

@(private = "file")
pack_font :: proc(spc: ^stbtt.pack_context, font: ^Font, file, fallback: string, face: c.int, size: f32, count: int) -> bool {
	data := font_data(file, fallback)
	// font_index is the TTC face index; for plain .ttf it must be 0.
	if data == nil || !stbtt.PackFontRange(spc, raw_data(data), face, size, FIRST_CHAR, i32(count), &font.chars[0]) {
		return false
	}
	ascent, descent, gap: f32
	stbtt.GetScaledFontVMetrics(raw_data(data), face, size, &ascent, &descent, &gap)
	font.ascent = math.round(ascent)
	font.height = math.round(ascent - descent)
	font.count = count
	return true
}

@(private = "file")
pack_icons :: proc(spc: ^stbtt.pack_context, fonts: ^Fonts, scale: f32) -> bool {
	data := HUGEICONS_TTF
	codepoints: [len(Demo_Icon)]rune
	for cp, icon in DEMO_ICON_CODEPOINTS {codepoints[int(icon)] = cp}
	sizes := [2]f32{18 * scale, 14 * scale}
	for i in 0 ..< 2 {
		r := stbtt.pack_range {
			font_size                   = sizes[i],
			array_of_unicode_codepoints = &codepoints[0],
			num_chars                   = len(Demo_Icon),
			chardata_for_range          = &fonts.icons[i][Demo_Icon(0)],
		}
		if !stbtt.PackFontRanges(spc, raw_data(data), 0, &r, 1) {
			return false
		}
	}
	fonts.icons_ok = true
	return true
}

@(private = "file")
pack_all :: proc(fonts: ^Fonts, scale: f32) -> bool {
	spc: stbtt.pack_context
	size := i32(fonts.atlas_size)
	if !stbtt.PackBegin(&spc, raw_data(fonts.pixels), size, size, 0, 1, nil) {
		return false
	}
	defer stbtt.PackEnd(&spc)
	// SFNS.ttf is single-face (index 0). Helvetica.ttc face 1 = Helvetica Bold, Menlo.ttc face 0 = Regular.
	font_size, title_size := f32(15), f32(24)
	pack_font(&spc, &fonts.body, "SFNS.ttf", "Helvetica.ttc", 0, font_size * scale, NUM_CHARS) or_return
	pack_font(&spc, &fonts.strong, "Helvetica.ttc", "SFNS.ttf", 1, font_size * scale, NUM_CHARS) or_return
	pack_font(&spc, &fonts.title, "Helvetica.ttc", "SFNS.ttf", 1, title_size * scale, NUM_CHARS) or_return
	pack_font(&spc, &fonts.mono, "SFNSMono.ttf", "Menlo.ttc", 0, (font_size - 1) * scale, NUM_CHARS) or_return
	pack_font(&spc, &fonts.hero, "Helvetica.ttc", "SFNS.ttf", 1, title_size * 2 * scale, HERO_CHARS) or_return
	return pack_icons(&spc, fonts, scale)
}

// Same growth loop as ferro: 1024 -> 4096 until everything fits.
fonts_bake :: proc(scale: f32) -> (fonts: Fonts, ok: bool) {
	for size := 1024; size <= 4096; size *= 2 {
		fonts = {atlas_size = size, pixels = make([]u8, size * size)}
		if pack_all(&fonts, scale) {
			return fonts, true
		}
		delete(fonts.pixels)
	}
	return {}, false
}

glyph_index :: proc(font: ^Font, r: rune) -> int {
	i := int(r) - FIRST_CHAR
	return i if i >= 0 && i < font.count else int('?') - FIRST_CHAR
}

text_width :: proc(font: ^Font, text: string) -> f32 {
	w: f32
	for r in text {
		w += font.chars[glyph_index(font, r)].xadvance
	}
	return w
}

@(private = "file")
atlas_quad :: proc(g: ^Gfx, atlas_size: int, b: stbtt.packedchar, x, y: f32, color: Color) {
	w, h := f32(b.x1 - b.x0), f32(b.y1 - b.y0)
	if w <= 0 || h <= 0 {
		return
	}
	a := f32(atlas_size)
	uv := [4]f32{f32(b.x0) / a, f32(b.y0) / a, f32(b.x1) / a, f32(b.y1) / a}
	push_quad(g, Quad{rect = {x, y, w, h}, uv = uv, color = color, params = {0, 0, 1, 0}})
}

draw_text :: proc(g: ^Gfx, fonts: ^Fonts, font: ^Font, text: string, x, y: f32, color: Color) -> f32 {
	pen := math.round(x)
	baseline := math.round(y) + font.ascent
	for r in text {
		b := font.chars[glyph_index(font, r)]
		atlas_quad(g, fonts.atlas_size, b, math.round(pen + b.xoff), baseline + b.yoff, color)
		pen += b.xadvance
	}
	return pen - x
}

// An icon centred on (cx, cy), from the icon FONT glyphs in the text atlas (mode 1, same as text).
glyph :: proc(g: ^Gfx, fonts: ^Fonts, icon: Demo_Icon, cx, cy: f32, color: Color, small := false) {
	if !fonts.icons_ok {
		return
	}
	b := fonts.icons[1 if small else 0][icon]
	atlas_quad(g, fonts.atlas_size, b, math.round(cx - f32(b.x1 - b.x0) / 2), math.round(cy - f32(b.y1 - b.y0) / 2), color)
}
