// In-process capture of our own composited window using CGWindowListCreateImage. Capturing your
// own windows does not require the Screen Recording permission (unlike `screencapture` for the
// whole screen), so this validates what actually lands on screen — including color management and
// any backing-scale compositing — while `screencapture` is unavailable in this environment.
package gfx_spike

import "core:fmt"
import cffi "core:c"
import CF "core:sys/darwin/CoreFoundation"
import CG "core:sys/darwin/CoreGraphics"

// Captures the spike window into a PNG. BestResolution asks for backing-store pixels (2x on retina),
// so the image size itself tells us whether the windowserver composites us at high resolution.
capture_own_window :: proc(path: string) -> bool {
	win_id := CG.WindowID(ctx.window->windowNumber())
	img := CG.WindowListCreateImage(
		CG.Rect{}, // null rect = window bounds
		.IncludingWindow,
		win_id,
		cast(CG.WindowImageOption)(u32(CG.WindowImageOption.BoundsIgnoreFraming) | u32(CG.WindowImageOption.BestResolution)),
	)
	if img == nil {
		fmt.eprintln("wshot: CGWindowListCreateImage returned nil (no permission or offscreen)")
		return false
	}
	defer CG.ImageRelease(img)
	w := int(CG.ImageGetWidth(img))
	h := int(CG.ImageGetHeight(img))
	provider := CG.ImageGetDataProvider(img)
	data := CG.DataProviderCopyData(provider)
	if data == nil {
		return false
	}
	defer CF.Release(cast(CF.TypeRef)data)
	length := int(CF.DataGetLength(data))
	ptr := CF.DataGetBytePtr(data)
	bpr := int(CG.ImageGetBytesPerRow(img))
	bpp := int(CG.ImageGetBitsPerPixel(img))
	fmt.printfln("wshot: captured %dx%d (bpp %d, bpr %d) — backing scale of windowserver image: %.2f",
		w, h, bpp, bpr, f64(w) / f64(ctx.window->frame().size.width))
	if bpp != 32 {
		fmt.eprintln("wshot: unexpected pixel depth")
		return false
	}
	// CG bitmaps here are BGRA8 premultiplied or straight depending on the source; convert byte order.
	src := ([^]u8)(ptr)
	rgba := make([]u8, w * h * 4, context.temp_allocator)
	for y in 0 ..< h {
		for x in 0 ..< w {
			si := y * bpr + x * 4
			di := (y * w + x) * 4
			if si + 4 <= length {
				b, g, r, a := src[si + 0], src[si + 1], src[si + 2], src[si + 3]
				rgba[di + 0] = r
				rgba[di + 1] = g
				rgba[di + 2] = b
				rgba[di + 3] = a
			}
		}
	}
	return png_write(path, w, h, rgba)
}
