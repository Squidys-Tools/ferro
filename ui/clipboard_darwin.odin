package ferro_ui

// macOS clipboard: NSPasteboard text and PNG images. The Windows side writes CF_DIB bitmaps; the
// pasteboard equivalent for image copying is PNG data under NSPasteboardTypePNG, which every
// image-aware paste target accepts.

import "core:os"
import "core:strings"
import NS "vendor:darwin/AppKit"

copy_image_to_clipboard :: proc(path: string) -> bool {
	png, err := os.read_entire_file(path, context.temp_allocator)
	if err != nil || len(png) == 0 {
		return false
	}
	pool := NS.AutoreleasePool.alloc()->init()
	defer pool->drain()
	data := NS.Data.dataWithBytes(raw_data(png), NS.UInteger(len(png)))
	if data == nil {
		return false
	}
	pasteboard := NS.Pasteboard.generalPasteboard()
	pasteboard->clearContents()
	return pasteboard->setData(data, NS.PasteboardTypePNG)
}

copy_to_clipboard :: proc(text: string) -> bool {
	pool := NS.AutoreleasePool.alloc()->init()
	defer pool->drain()
	pasteboard := NS.Pasteboard.generalPasteboard()
	pasteboard->clearContents()
	return pasteboard->setString(ns_str(text), NS.PasteboardTypeString)
}

// Reads plain text from the clipboard for Ctrl+V in multi-line fields.
read_clipboard_text :: proc(allocator := context.temp_allocator) -> (string, bool) {
	pool := NS.AutoreleasePool.alloc()->init()
	defer pool->drain()
	pasteboard := NS.Pasteboard.generalPasteboard()
	str := pasteboard->stringForType(NS.PasteboardTypeString)
	if str == nil {
		return "", false
	}
	text := str->odinString()
	if len(text) == 0 {
		return "", false
	}
	if len(text) > 16384 {
		text = text[:16384]
	}
	return strings.clone(text, allocator), true
}
