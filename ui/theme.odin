package ferro_ui

// Themes. The layout and navigation are fixed; a theme only changes how things look.
//
// A theme file can be as small as `{"name": "...", "canvas": "#..", "accent": "#.."}`: every other colour is
// derived from those two, with text nudged until it's readable. Beyond that a theme can set any colour by name
// (`colors`) and restyle any named part of the UI (`slots`): fill, border, corner radius, text colour and an
// effect (paper grain, brush stroke, ensō, ink mountains, greyscale icons). Slot names are stable, so themes keep
// working as the app changes. A `"button:hover"` style starts from `"button"`, so overriding the base slot
// restyles its states too.

import "core:encoding/json"
import "core:fmt"
import "core:math"
import "core:os"
import "core:path/filepath"
import "core:reflect"
import "core:slice"
import "core:strconv"
import "core:strings"

Color :: [4]f32

Theme_Colors :: struct {
	canvas:        Color,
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
	warning:       Color,
	danger:        Color,
	track:         Color,
}

Effect :: enum {
	None,
	Paper, // fill colour with paper grain; `strength` = grain amount
	Brush, // a tapered ink stroke across the rect
	Enso, // a hand-drawn circle (used by `logo`)
	Mountains, // ink-wash ridges in the lower part of the rect; `strength` = opacity
	Greyscale, // images are drawn without colour (used by `icon`)
	Gradient, // vertical blend from `fill` (top) to `border` (bottom)
}

Style :: struct {
	fill:         Color,
	border:       Color,
	border_width: f32, // device-independent pixels
	radius:       f32,
	text:         Color,
	effect:       Effect,
	strength:     f32,
	image:        string, // file in the themes folder, drawn over the fill (cover-fit)
	image_opacity: f32,
}

Slot :: enum {
	Window,
	Topbar,
	Hero,
	Sidebar,
	Content,
	Logo,
	Avatar,
	Window_Close_Hover,
	Card,
	Card_Hover,
	Card_Selected,
	Panel,
	Menu,
	Toast,
	Log,
	Nav_Item,
	Nav_Item_Hover,
	Nav_Item_Selected,
	Button,
	Button_Hover,
	Button_Primary,
	Button_Primary_Hover,
	Button_Danger,
	Button_Danger_Hover,
	Button_Ghost_Hover,
	Input,
	Input_Focus,
	Focus,
	Segmented,
	Segmented_Item_Hover,
	Segmented_Item_Selected,
	Tab,
	Tab_Selected,
	Page_Title,
	Row_Hover,
	Dialog,
	Dialog_Backdrop,
	Progress,
	Progress_Fill,
	Slider,
	Slider_Fill,
	Slider_Knob,
	Scrollbar,
	Icon,
	Skin,
}

SLOT_NAMES := [Slot]string {
	.Window                  = "window",
	.Topbar                  = "topbar",
	.Hero                    = "hero",
	.Sidebar                 = "sidebar",
	.Content                 = "content",
	.Logo                    = "logo",
	.Avatar                  = "avatar",
	.Window_Close_Hover      = "window.close:hover",
	.Card                    = "card",
	.Card_Hover              = "card:hover",
	.Card_Selected           = "card:selected",
	.Panel                   = "panel",
	.Menu                    = "menu",
	.Toast                   = "toast",
	.Log                     = "log",
	.Nav_Item                = "nav.item",
	.Nav_Item_Hover          = "nav.item:hover",
	.Nav_Item_Selected       = "nav.item:selected",
	.Button                  = "button",
	.Button_Hover            = "button:hover",
	.Button_Primary          = "button.primary",
	.Button_Primary_Hover    = "button.primary:hover",
	.Button_Danger           = "button.danger",
	.Button_Danger_Hover     = "button.danger:hover",
	.Button_Ghost_Hover      = "button.ghost:hover",
	.Input                   = "input",
	.Input_Focus             = "input:focus",
	.Focus                   = "focus",
	.Segmented               = "segmented",
	.Segmented_Item_Hover    = "segmented.item:hover",
	.Segmented_Item_Selected = "segmented.item:selected",
	.Tab                     = "tab",
	.Tab_Selected            = "tab:selected",
	.Page_Title              = "page.title",
	.Row_Hover               = "row:hover",
	.Dialog                  = "dialog",
	.Dialog_Backdrop         = "dialog.backdrop",
	.Progress                = "progress",
	.Progress_Fill           = "progress.fill",
	.Slider                  = "slider",
	.Slider_Fill             = "slider.fill",
	.Slider_Knob             = "slider.knob",
	.Scrollbar               = "scrollbar",
	.Icon                    = "icon",
	.Skin                    = "skin",
}

EFFECT_NAMES := [Effect]string {
	.None      = "none",
	.Paper     = "paper",
	.Brush     = "brush",
	.Enso      = "enso",
	.Mountains = "mountains",
	.Greyscale = "greyscale",
	.Gradient  = "gradient",
}

Theme :: struct {
	name:         string,
	font_family:  string,
	title_family: string,
	mono_family:  string, // logs
	font_size:    f32,
	title_size:   f32,
	spacing:      f32,
	colors:       Theme_Colors,
	slots:        [Slot]Style,
	owned:        bool, // strings are heap-allocated (loaded from a file)
}

// Shape of a theme file on disk. Everything but `canvas` and `accent` is optional.
Theme_File :: struct {
	name:    string,
	canvas:  string,
	accent:  string,
	radius:  Maybe(f32),
	spacing: Maybe(f32),
	font:    struct {
		family:       string,
		title_family: string,
		mono_family:  string,
		size:         Maybe(f32),
		title_size:   Maybe(f32),
	},
	colors:  map[string]string,
	slots:   map[string]Slot_File,
}

Slot_File :: struct {
	fill:         Maybe(string),
	border:       Maybe(string),
	border_width: Maybe(f32),
	radius:       Maybe(f32),
	text:         Maybe(string),
	effect:       Maybe(string),
	strength:     Maybe(f32),
	image:        Maybe(string),
	image_opacity: Maybe(f32),
}

DEFAULT_THEME_ID :: "ferro-dark"
DEFAULT_CANVAS :: Color{0.063, 0.067, 0.075, 1} // #101113
DEFAULT_ACCENT :: Color{0.333, 0.502, 1.000, 1} // #5580ff
DEFAULT_RADIUS :: 8

default_theme :: proc() -> Theme {
	t := Theme {
		name         = "Ferro Dark",
		font_family  = "segoeui.ttf",
		title_family = "seguisb.ttf",
		mono_family  = "consola.ttf",
		font_size    = 15,
		title_size   = 24,
		spacing      = 12,
		colors       = derive_colors(DEFAULT_CANVAS, DEFAULT_ACCENT),
	}
	t.slots = default_slots(t.colors, DEFAULT_RADIUS)
	return t
}

// ---------------------------------------------------------------------------------------------------------------
// Colour maths

mix :: proc(a, b: Color, t: f32) -> Color {
	return a + (b - a) * t
}

WHITE :: Color{1, 1, 1, 1}
BLACK :: Color{0, 0, 0, 1}

luminance :: proc(c: Color) -> f32 {
	channel :: proc(v: f32) -> f32 {
		return v / 12.92 if v <= 0.03928 else math.pow((v + 0.055) / 1.055, 2.4)
	}
	return 0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
}

contrast :: proc(a, b: Color) -> f32 {
	la, lb := luminance(a), luminance(b)
	return (max(la, lb) + 0.05) / (min(la, lb) + 0.05)
}

// Moves `fg` towards white or black (whichever contrasts with `bg`) until the WCAG ratio reaches `minimum`.
readable :: proc(fg, bg: Color, minimum: f32) -> Color {
	target := WHITE if luminance(bg) < 0.4 else BLACK
	c := fg
	for i := 0; i < 20 && contrast(c, bg) < minimum; i += 1 {
		c = mix(c, target, 0.15)
	}
	c.a = fg.a
	return c
}

// The whole palette from a background and an accent (dark appearance).
derive_colors :: proc(canvas, accent: Color) -> Theme_Colors {
	c := Theme_Colors {
		canvas        = canvas,
		sidebar       = mix(canvas, BLACK, 0.25),
		surface       = mix(canvas, WHITE, 0.055),
		surface_hover = mix(canvas, WHITE, 0.095),
		border        = mix(canvas, WHITE, 0.13),
		track         = mix(canvas, WHITE, 0.10),
		text          = mix(WHITE, canvas, 0.08),
		text_muted    = mix(WHITE, canvas, 0.45),
		accent        = accent,
		accent_hover  = mix(accent, WHITE, 0.12),
		success       = {0.290, 0.871, 0.502, 1},
		warning       = {0.984, 0.749, 0.141, 1},
		danger        = {0.973, 0.443, 0.443, 1},
	}
	c.accent_text = WHITE if contrast(WHITE, accent) >= contrast(BLACK, accent) else BLACK
	return c
}

// Keeps text legible whatever a theme sets.
enforce_contrast :: proc(c: ^Theme_Colors) {
	c.text = readable(c.text, c.canvas, 7)
	c.text_muted = readable(c.text_muted, c.canvas, 3.5)
	// Accent is a control fill and a selection colour, so it has to stand out from the window too.
	c.accent = readable(c.accent, c.canvas, 2)
	c.accent_hover = readable(c.accent_hover, c.canvas, 2)
	c.accent_text = readable(c.accent_text, c.accent, 4.5)
}

// What every slot looks like before a theme touches it.
default_slots :: proc(c: Theme_Colors, radius: f32) -> (s: [Slot]Style) {
	box :: proc(fill, border: Color, bw, radius: f32, text: Color) -> Style {
		return {fill = fill, border = border, border_width = bw, radius = radius, text = text}
	}
	none: Color
	danger_text := WHITE if contrast(WHITE, c.danger) >= contrast(BLACK, c.danger) else BLACK
	danger_hover := mix(c.danger, WHITE, 0.12)
	danger_hover_text := WHITE if contrast(WHITE, danger_hover) >= contrast(BLACK, danger_hover) else BLACK
	s[.Window] = box(c.canvas, none, 0, 0, c.text)
	s[.Topbar] = box(none, none, 0, 0, c.text) // `border` draws a line under it
	// Behind the home screen: a soft accent glow fading into the canvas.
	s[.Hero] = box(mix(c.canvas, c.accent, 0.16), c.canvas, 0, 0, c.text)
	s[.Hero].effect = .Gradient
	s[.Hero].strength = 0.2 // tint from the selected instance
	s[.Sidebar] = box(none, c.border, 0, 0, c.text) // settings section list; `border` is the divider line
	s[.Content] = box(none, none, 0, 0, c.text)
	s[.Logo] = box(none, none, 0, 0, c.text)
	s[.Avatar] = box(c.accent, none, 0, radius, c.accent_text)
	s[.Window_Close_Hover] = box({0.769, 0.169, 0.110, 1}, none, 0, 0, WHITE)
	// Cards get a per-instance tint over their fill; `strength` is how strong (0 turns it off).
	s[.Card] = box(c.surface, c.border, 1, radius + 2, c.text)
	s[.Card].strength = 0.35
	s[.Card_Hover] = box(c.surface_hover, mix(c.border, c.text, 0.25), 1, radius + 2, c.text)
	s[.Card_Selected] = box(c.surface, c.accent, 1.5, radius + 2, c.text)
	s[.Panel] = box(mix(c.canvas, WHITE, 0.04), c.border, 1, radius + 2, c.text)
	s[.Menu] = box(mix(c.canvas, WHITE, 0.06), c.border, 1, radius + 4, c.text)
	s[.Toast] = box(mix(c.canvas, WHITE, 0.08), c.border, 1, radius + 2, c.text)
	s[.Log] = box(mix(c.canvas, BLACK, 0.3), c.border, 1, radius + 2, c.text) // the log viewer's text area
	s[.Nav_Item] = box(none, none, 0, radius, c.text)
	s[.Nav_Item_Hover] = box(c.surface, none, 0, radius, c.text)
	s[.Nav_Item_Selected] = box(c.surface_hover, none, 0, radius, c.text)
	s[.Button] = box(c.surface, c.border, 1, radius, c.text)
	s[.Button_Hover] = box(c.surface_hover, c.border, 1, radius, c.text)
	s[.Button_Primary] = box(c.accent, none, 0, radius, c.accent_text)
	s[.Button_Primary_Hover] = box(c.accent_hover, none, 0, radius, c.accent_text)
	s[.Button_Danger] = box(c.danger, none, 0, radius, danger_text)
	s[.Button_Danger_Hover] = box(danger_hover, none, 0, radius, danger_hover_text)
	s[.Button_Ghost_Hover] = box(c.surface_hover, none, 0, radius, c.text)
	s[.Input] = box(c.surface, c.border, 1, radius, c.text)
	s[.Input_Focus] = box(c.surface, c.accent, 1.5, radius, c.text)
	s[.Focus] = box(none, c.accent, 2, radius + 3, c.text)
	s[.Segmented] = box(c.surface, c.border, 1, radius, c.text)
	s[.Segmented_Item_Hover] = box(c.surface_hover, none, 0, max(radius - 2, 0), c.text)
	s[.Segmented_Item_Selected] = box(c.accent, none, 0, max(radius - 2, 0), c.accent_text)
	s[.Tab] = box(none, none, 0, 1, c.text_muted)
	s[.Tab_Selected] = box(c.accent, none, 0, 1, c.text) // fill is the underline
	s[.Page_Title] = box(none, none, 0, 1, c.text) // fill is an optional underline
	s[.Row_Hover] = box(c.surface, none, 0, radius, c.text)
	s[.Dialog] = box(mix(c.canvas, WHITE, 0.035), c.border, 1, radius + 4, c.text)
	s[.Dialog_Backdrop] = box({0, 0, 0, 0.55}, none, 0, 0, c.text)
	s[.Progress] = box(c.track, none, 0, 2, c.text)
	s[.Progress_Fill] = box(c.accent, none, 0, 2, c.text)
	s[.Slider] = box(c.track, none, 0, 2, c.text)
	s[.Slider_Fill] = box(c.accent, none, 0, 2, c.text)
	s[.Slider_Knob] = box(c.text, none, 0, 99, c.text)
	s[.Scrollbar] = box(c.border, none, 0, 2, c.text)
	s[.Icon] = box(none, none, 0, radius, c.text)
	s[.Skin] = box(mix(c.canvas, WHITE, 0.08), c.border, 1, radius, c.text)
	return
}

// ---------------------------------------------------------------------------------------------------------------
// Loading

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

slot_by_name :: proc(name: string) -> (Slot, bool) {
	for n, slot in SLOT_NAMES {
		if n == name {return slot, true}
	}
	return {}, false
}

// `button.primary:hover` -> `button.primary`; base slots have no parent.
slot_parent :: proc(slot: Slot) -> (Slot, bool) {
	name := SLOT_NAMES[slot]
	i := strings.index_byte(name, ':')
	if i < 0 {
		return {}, false
	}
	return slot_by_name(name[:i])
}

apply_slot :: proc(style: ^Style, f: Slot_File, allocator := context.allocator) {
	if v, ok := f.image.?; ok {
		// Only a bare file name: images must live in the themes folder.
		style.image = strings.clone(filepath.base(v), allocator) if v != "" else ""
		if style.image_opacity == 0 {style.image_opacity = 1}
	}
	if v, ok := f.image_opacity.?; ok {style.image_opacity = clamp(v, 0, 1)}
	if v, ok := f.fill.?; ok {if c, parsed := parse_hex(v); parsed {style.fill = c}}
	if v, ok := f.border.?; ok {if c, parsed := parse_hex(v); parsed {style.border = c}}
	if v, ok := f.text.?; ok {if c, parsed := parse_hex(v); parsed {style.text = c}}
	if v, ok := f.border_width.?; ok {style.border_width = clamp(v, 0, 8)}
	if v, ok := f.radius.?; ok {style.radius = clamp(v, 0, 999)}
	if v, ok := f.strength.?; ok {style.strength = clamp(v, 0, 1)}
	if v, ok := f.effect.?; ok {
		for name, e in EFFECT_NAMES {
			if name == v {style.effect = e}
		}
	}
}

// Reads and parses a theme file (strings in the temp allocator unless given another).
theme_read :: proc(path: string, allocator := context.temp_allocator) -> (file: Theme_File, ok: bool) {
	data, err := os.read_entire_file(path, context.temp_allocator)
	if err != nil {
		return
	}
	if json.unmarshal(data, &file, allocator = allocator) != nil {
		return
	}
	return file, true
}

// Loads a theme over the defaults. Unknown names are ignored; an unreadable file returns ok = false so the
// caller keeps the current theme (editors often save a file in several partial writes).
theme_load :: proc(path: string, allocator := context.allocator) -> (theme: Theme, ok: bool) {
	file := theme_read(path) or_return
	return theme_build(&file, filepath.stem(path), allocator), true
}

// Turns a parsed (or edited) theme file into a ready-to-draw theme.
theme_build :: proc(file: ^Theme_File, fallback_name: string, allocator := context.allocator) -> (theme: Theme) {
	theme = default_theme()
	theme.owned = true
	theme.name = strings.clone(file.name if file.name != "" else fallback_name, allocator)
	theme.font_family = strings.clone(file.font.family if file.font.family != "" else theme.font_family, allocator)
	theme.title_family = strings.clone(file.font.title_family if file.font.title_family != "" else theme.title_family, allocator)
	theme.mono_family = strings.clone(file.font.mono_family if file.font.mono_family != "" else theme.mono_family, allocator)
	theme.font_size = clamp(file.font.size.? or_else theme.font_size, 10, 28)
	theme.title_size = clamp(file.font.title_size.? or_else theme.title_size, 14, 48)
	theme.spacing = clamp(file.spacing.? or_else theme.spacing, 6, 24)

	canvas := parse_hex(file.canvas) or_else DEFAULT_CANVAS
	accent := parse_hex(file.accent) or_else DEFAULT_ACCENT
	theme.colors = derive_colors(canvas, accent)
	for field in reflect.struct_fields_zipped(Theme_Colors) {
		if hex, found := file.colors[field.name]; found {
			if c, parsed := parse_hex(hex); parsed {
				(^Color)(uintptr(&theme.colors) + field.offset)^ = c
			}
		}
	}
	enforce_contrast(&theme.colors)

	theme.slots = default_slots(theme.colors, clamp(file.radius.? or_else DEFAULT_RADIUS, 0, 24))
	// Base slots first, so their overrides flow into their states; then the states themselves.
	for pass in 0 ..< 2 {
		for name, f in file.slots {
			slot := slot_by_name(name) or_continue
			_, has_parent := slot_parent(slot)
			if pass == 0 && !has_parent {
				apply_slot(&theme.slots[slot], f, allocator)
				for child in Slot {
					if p, ok := slot_parent(child); ok && p == slot {apply_slot(&theme.slots[child], f, allocator)}
				}
			} else if pass == 1 && has_parent {
				apply_slot(&theme.slots[slot], f, allocator)
			}
		}
	}
	return
}

theme_destroy :: proc(t: ^Theme) {
	if t.owned {
		delete(t.name)
		delete(t.font_family)
		delete(t.title_family)
		delete(t.mono_family)
		// Child slots may share their parent's image string; free each distinct one once.
		seen: map[rawptr]bool
		defer delete(seen)
		for st in t.slots {
			if st.image != "" && raw_data(st.image) not_in seen {
				seen[raw_data(st.image)] = true
				delete(st.image)
			}
		}
	}
}

// `#rrggbb` (or `#rrggbbaa` when not opaque).
color_hex :: proc(c: Color, allocator := context.temp_allocator) -> string {
	b :: proc(v: f32) -> int {return int(math.round(clamp(v, 0, 1) * 255))}
	if c.a >= 0.999 {
		return fmt.aprintf("#%02x%02x%02x", b(c.r), b(c.g), b(c.b), allocator = allocator)
	}
	return fmt.aprintf("#%02x%02x%02x%02x", b(c.r), b(c.g), b(c.b), b(c.a), allocator = allocator)
}

rgb_to_hsv :: proc(c: Color) -> (h, s, v: f32) {
	mx := max(c.r, c.g, c.b)
	mn := min(c.r, c.g, c.b)
	d := mx - mn
	v = mx
	s = 0 if mx == 0 else d / mx
	switch {
	case d == 0: h = 0
	case mx == c.r: h = 60 * math.mod((c.g - c.b) / d, 6)
	case mx == c.g: h = 60 * ((c.b - c.r) / d + 2)
	case: h = 60 * ((c.r - c.g) / d + 4)
	}
	if h < 0 {h += 360}
	return
}

hsv_to_rgb :: proc(h, s, v, a: f32) -> Color {
	c := v * s
	x := c * (1 - abs(math.mod(h / 60, 2) - 1))
	m := v - c
	r, g, b: f32
	switch {
	case h < 60: r, g, b = c, x, 0
	case h < 120: r, g, b = x, c, 0
	case h < 180: r, g, b = 0, c, x
	case h < 240: r, g, b = 0, x, c
	case h < 300: r, g, b = x, 0, c
	case: r, g, b = c, 0, x
	}
	return {r + m, g + m, b + m, a}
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
