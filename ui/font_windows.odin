package ferro_ui

// Windows font lookup: system fonts in C:\Windows\Fonts; everything is a plain single-face .ttf.

import "core:path/filepath"

font_system_path :: proc(name: string) -> string {
	joined, _ := filepath.join({"C:\\Windows\\Fonts", name}, context.temp_allocator)
	return joined
}

// Themed family with the Segoe UI/Consolas fallbacks the default theme already names.
font_spec :: proc(family: string, role: Font_Role) -> Font_Spec {
	switch role {
	case .Body:   return {family, "segoeui.ttf", 0}
	case .Strong: return {family, "seguisb.ttf", 0}
	case .Mono:   return {family, "consola.ttf", 0}
	}
	return {family, "segoeui.ttf", 0}
}
