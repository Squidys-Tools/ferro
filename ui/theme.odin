package ferro_ui

import "core:encoding/json"
import "core:os"
import "core:path/filepath"
import "core:reflect"
import "core:slice"
import "core:strconv"
import "core:strings"

Color :: [4]f32

// Every color the UI draws with. A theme file may set any subset; the rest come from the default theme.
Theme_Colors :: struct {
	background:    Color,
	sidebar:       Color,
	surface:       Color,
	surface_hover: Color,
	border:        Color,
	text:          Color,
	text_muted:    Color,
	accent:        Color,
	accent_hover:  Color,
	accent_text:   Color,
	success:       Color,
	danger:        Color,
	track:         Color,
	caption:       Color,
}

Theme :: struct {
	name:         string,
	dark:         bool,
	radius:       f32,
	spacing:      f32,
	font_family:  string,
	title_family: string,
	font_size:    f32,
	title_size:   f32,
	colors:       Theme_Colors,
	decor:        Theme_Decor,
	owned:        bool, // strings are heap-allocated (loaded from a file)
}

// Optional painterly elements drawn by the shader.
Theme_Decor :: struct {
	paper_grain: f32, // 0 = flat background, 1 = strong washi texture
	brush:       bool, // primary buttons and selections are ink brush strokes
	enso:        bool, // zen circle next to the logo
	mountains:   f32, // opacity of the ink-wash landscape behind the content (0 = off)
	monochrome_icons: bool, // draw project icons in greyscale
}

// Shape of a theme file on disk.
Theme_File :: struct {
	name:         string,
	dark:         Maybe(bool),
	radius:       Maybe(f32),
	spacing:      Maybe(f32),
	font_family:  string,
	title_family: string,
	font_size:    Maybe(f32),
	title_size:   Maybe(f32),
	colors:       map[string]string,
	decor:        struct {
		paper_grain: Maybe(f32),
		brush:       Maybe(bool),
		enso:        Maybe(bool),
		mountains:   Maybe(f32),
		monochrome_icons: Maybe(bool),
	},
}

// Built-in fallback: the Sumi palette with system fonts, used until a theme file loads.
DEFAULT_THEME :: Theme {
	name         = "Sumi",
	dark         = false,
	radius       = 2,
	spacing      = 12,
	font_family  = "segoeui.ttf",
	title_family = "seguisb.ttf",
	font_size    = 15,
	title_size   = 28,
	colors       = {
		background    = {0.937, 0.929, 0.902, 1},
		sidebar       = {0.906, 0.894, 0.859, 1},
		surface       = {0.969, 0.961, 0.937, 1},
		surface_hover = {0.078, 0.078, 0.078, 0.07},
		border        = {0.078, 0.078, 0.078, 0.22},
		text          = {0.078, 0.078, 0.078, 1},
		text_muted    = {0.420, 0.408, 0.384, 1},
		accent        = {0.078, 0.078, 0.078, 1},
		accent_hover  = {0.180, 0.180, 0.180, 1},
		accent_text   = {0.937, 0.929, 0.902, 1},
		success       = {0.078, 0.078, 0.078, 1},
		danger        = {0, 0, 0, 1},
		track         = {0.078, 0.078, 0.078, 0.12},
		caption       = {0.937, 0.929, 0.902, 1},
	},
	decor        = {paper_grain = 1, brush = true, enso = true, mountains = 0.12, monochrome_icons = true},
}

parse_hex :: proc(s: string) -> (c: Color, ok: bool) {
	hex := strings.trim_prefix(strings.trim_space(s), "#")
	if len(hex) != 6 && len(hex) != 8 {
		return
	}
	value := strconv.parse_u64_of_base(hex, 16) or_return
	if len(hex) == 6 {
		value = value << 8 | 0xff
	}
	for i in 0 ..< 4 {
		c[i] = f32((value >> uint(24 - 8 * i)) & 0xff) / 255
	}
	return c, true
}

// Loads a theme file over the defaults. Unknown color names are ignored, bad files return ok = false
// so the caller keeps the current theme (editors often save a file in several partial writes).
theme_load :: proc(path: string, allocator := context.allocator) -> (theme: Theme, ok: bool) {
	data, err := os.read_entire_file(path, context.temp_allocator)
	if err != nil {
		return
	}
	file: Theme_File
	if json.unmarshal(data, &file, allocator = context.temp_allocator) != nil {
		return
	}
	theme = DEFAULT_THEME
	theme.owned = true
	theme.name = strings.clone(file.name if file.name != "" else filepath.stem(path), allocator)
	theme.dark = file.dark.? or_else theme.dark
	theme.radius = file.radius.? or_else theme.radius
	theme.spacing = file.spacing.? or_else theme.spacing
	theme.font_size = file.font_size.? or_else theme.font_size
	theme.title_size = file.title_size.? or_else theme.title_size
	theme.font_family = strings.clone(file.font_family if file.font_family != "" else theme.font_family, allocator)
	theme.title_family = strings.clone(file.title_family if file.title_family != "" else theme.title_family, allocator)
	theme.decor = {
		paper_grain = file.decor.paper_grain.? or_else 0,
		brush       = file.decor.brush.? or_else false,
		enso        = file.decor.enso.? or_else false,
		mountains   = file.decor.mountains.? or_else 0,
		monochrome_icons = file.decor.monochrome_icons.? or_else false,
	}
	for field in reflect.struct_fields_zipped(Theme_Colors) {
		if hex, found := file.colors[field.name]; found {
			if c, parsed := parse_hex(hex); parsed {
				(^Color)(uintptr(&theme.colors) + field.offset)^ = c
			}
		}
	}
	return theme, true
}

theme_destroy :: proc(t: ^Theme) {
	if t.owned {
		delete(t.name)
		delete(t.font_family)
		delete(t.title_family)
	}
}

// Sorted `*.json` file stems in `dir`.
theme_list :: proc(dir: string, allocator := context.allocator) -> []string {
	entries, err := os.read_directory_by_path(dir, -1, context.temp_allocator)
	if err != nil {
		return nil
	}
	names := make([dynamic]string, allocator)
	for e in entries {
		if strings.has_suffix(e.name, ".json") {
			append(&names, strings.clone(strings.trim_suffix(e.name, ".json"), allocator))
		}
	}
	slice.sort(names[:])
	return names[:]
}
