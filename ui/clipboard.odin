package ferro_ui

import "core:image"
import "core:image/png"
import win "core:sys/windows"

// Puts a PNG on the clipboard as CF_DIB (BITMAPINFOHEADER + top-down 32-bit BGRA pixels).
copy_image_to_clipboard :: proc(path: string) -> bool {
	img, err := png.load(path, image.Options{.alpha_add_if_missing})
	if err != nil || img == nil {
		return false
	}
	defer png.destroy(img)
	pixel_count := img.width * img.height
	if img.depth != 8 || img.channels != 4 || len(img.pixels) < pixel_count * 4 {
		return false
	}

	pixel_bytes := pixel_count * 4
	total := size_of(win.BITMAPINFOHEADER) + pixel_bytes
	if !win.OpenClipboard(app.hwnd) {
		return false
	}
	defer win.CloseClipboard()
	win.EmptyClipboard()
	mem := win.GlobalAlloc(win.GMEM_MOVEABLE, uint(total))
	if mem == nil {
		return false
	}
	locked := win.GlobalLock(win.HGLOBAL(mem))
	if locked == nil {
		win.GlobalFree(mem)
		return false
	}
	header := win.BITMAPINFOHEADER{
		biSize = u32(size_of(win.BITMAPINFOHEADER)),
		biWidth = i32(img.width),
		biHeight = -i32(img.height),
		biPlanes = 1,
		biBitCount = 32,
		biCompression = 0,
		biSizeImage = u32(pixel_bytes),
	}
	(^win.BITMAPINFOHEADER)(locked)^ = header
	out := ([^]u8)(locked)
	for i in 0 ..< pixel_count {
		src, dst := i * 4, size_of(win.BITMAPINFOHEADER) + i * 4
		out[dst] = img.pixels[src + 2]
		out[dst + 1] = img.pixels[src + 1]
		out[dst + 2] = img.pixels[src]
		out[dst + 3] = img.pixels[src + 3]
	}
	win.GlobalUnlock(win.HGLOBAL(mem))
	if win.SetClipboardData(win.CF_DIB, win.HANDLE(mem)) == nil {
		win.GlobalFree(mem)
		return false
	}
	return true
}
