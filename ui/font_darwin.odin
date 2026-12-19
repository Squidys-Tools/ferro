package ferro_ui

// macOS font lookup: /System/Library/Fonts (then Supplemental). The system fonts are TrueType
// collections or single-face files validated in spike/macos/integrated:
//   SFNS.ttf        single-face, the system font            -> body text
//   Helvetica.ttc   face 1 = Helvetica Bold                 -> strong/title/hero
//   SFNSMono.ttf    single-face monospace (macOS 12+)       -> mono
//   Menlo.ttc       face 0, always present                  -> mono fallback

import "core:os"
import "core:path/filepath"

font_system_path :: proc(name: string) -> string {
	joined, _ := filepath.join({"/System/Library/Fonts", name}, context.temp_allocator)
	if os.exists(joined) {
		return joined
	}
	supplemental, _ := filepath.join({"/System/Library/Fonts/Supplemental", name}, context.temp_allocator)
	if os.exists(supplemental) {
		return supplemental
	}
	return joined // missing: the next fallback in font_data gets its turn
}

// The default theme names Windows font files, so on macOS the fallback is what renders for the stock
// theme. A theme that ships fonts in <themes>/fonts or names an absolute path still wins in font_path.
font_spec :: proc(family: string, role: Font_Role) -> Font_Spec {
	switch role {
	case .Body:   return {family, "SFNS.ttf", 0}
	case .Strong: return {family, "Helvetica.ttc", 1}
	case .Mono:   return {family, "SFNSMono.ttf", 0}
	}
	return {family, "SFNS.ttf", 0}
}
