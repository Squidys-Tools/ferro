// Framebuffer readback + minimal PNG writer for validating what the renderer actually produces,
// independent of macOS screen-recording permissions. Copies the presented drawable into a shared
// buffer with a blit encoder, byte-swaps BGRA -> RGBA, and writes a PNG using zlib "stored"
// blocks (no compression, always valid).
package integrated

import "core:hash"
import "core:mem"
import "core:os"
import NS "core:sys/darwin/Foundation"
import MTL "vendor:darwin/Metal"

png_chunk :: proc(buf: ^[dynamic]u8, type: [4]u8, data: []u8) {
	be32 :: proc(v: u32) -> [4]u8 {
		return {u8(v >> 24), u8(v >> 16), u8(v >> 8), u8(v)}
	}
	append(buf, be32(u32(len(data)))[0], be32(u32(len(data)))[1], be32(u32(len(data)))[2], be32(u32(len(data)))[3])
	start := len(buf^)
	for b in type {append(buf, b)}
	for b in data {append(buf, b)}
	crc := hash.crc32(buf[start:])
	c := be32(crc)
	append(buf, c[0], c[1], c[2], c[3])
}

// Writes RGBA8 pixels as a PNG. zlib stream = stored deflate blocks + adler32.
png_write :: proc(path: string, width, height: int, rgba: []u8) -> bool {
	// raw image data: filter byte 0 per row
	row := width * 4
	raw := make([]u8, (row + 1) * height, context.temp_allocator)
	for y in 0 ..< height {
		copy(raw[y * (row + 1) + 1:], rgba[y * row:][:row])
	}

	zbuf := make([dynamic]u8, context.temp_allocator)
	append(&zbuf, 0x78, 0x01) // zlib header: deflate, 32k window, no compression hint
	pos := 0
	for pos < len(raw) {
		n := min(len(raw) - pos, 65535)
		final := u8(1) if pos + n == len(raw) else u8(0)
		append(&zbuf, final)
		append(&zbuf, u8(n & 0xff), u8(n >> 8), u8(~n & 0xff), u8((~n >> 8) & 0xff))
		for b in raw[pos:pos + n] {append(&zbuf, b)}
		pos += n
	}
	// adler32 of the uncompressed data
	s1, s2: u32 = 1, 0
	for b in raw {
		s1 = (s1 + u32(b)) % 65521
		s2 = (s2 + s1) % 65521
	}
	adler := s2 << 16 | s1
	append(&zbuf, u8(adler >> 24), u8(adler >> 16), u8(adler >> 8), u8(adler))

	out := make([dynamic]u8, context.temp_allocator)
	for b in ([]u8{137, 80, 78, 71, 13, 10, 26, 10}) {append(&out, b)}
	ihdr := make([dynamic]u8, context.temp_allocator)
	be32 :: proc(v: u32) -> [4]u8 {
		return {u8(v >> 24), u8(v >> 16), u8(v >> 8), u8(v)}
	}
	w, h := be32(u32(width)), be32(u32(height))
	for b in w {append(&ihdr, b)}
	for b in h {append(&ihdr, b)}
	append(&ihdr, 8, 6, 0, 0, 0) // 8-bit RGBA, no interlace
	png_chunk(&out, "IHDR", ihdr[:])
	png_chunk(&out, "IDAT", zbuf[:])
	png_chunk(&out, "IEND", nil)
	return os.write_entire_file(path, out[:]) == nil
}

// Renders one frame and instead of presenting, copies the drawable into a shared buffer and
// writes it as RGBA PNG. Uses exactly the same render pass as normal presentation.
gfx_frame_dump_png :: proc(g: ^Gfx, clear_color: Color, path: string) -> bool {
	if g.device == nil || g.layer == nil || g.width == 0 {
		return false
	}
	NS.scoped_autoreleasepool()
	drawable := g.layer->nextDrawable()
	if drawable == nil {
		return false
	}
	count := len(g.quads)
	cb := g.queue->commandBuffer()

	rpd := MTL.RenderPassDescriptor.renderPassDescriptor()
	att := rpd->colorAttachments()->objectAtIndexedSubscript(0)
	att->setTexture(drawable->texture())
	att->setLoadAction(.Clear)
	att->setStoreAction(.Store)
	att->setClearColor(MTL.ClearColor{f64(clear_color.r), f64(clear_color.g), f64(clear_color.b), f64(clear_color.a)})

	enc := cb->renderCommandEncoderWithDescriptor(rpd)
	enc->setCullMode(.None)
	enc->setRenderPipelineState(g.pipeline)
	globals := [4]f32{f32(g.width), f32(g.height), 0, 0}
	enc->setVertexBytes(mem.ptr_to_bytes(&globals), 0)
	if count > 0 {
		instances := g.device->newBufferWithBytes(raw_data(g.quads), NS.UInteger(count * size_of(Quad)), {})
		if instances != nil {
			enc->setVertexBuffer(instances, 0, 1)
		}
	}
	enc->setFragmentTexture(g.atlas_tex, 0)
	enc->setFragmentTexture(g.icon_tex, 1)
	enc->setFragmentTexture(g.image_tex, 2)
	enc->setFragmentTexture(g.thumb_tex, 3)
	enc->setFragmentTexture(g.skin_tex, 4)
	enc->setFragmentSamplerState(g.linear_sampler, 0)
	enc->setFragmentSamplerState(g.point_sampler, 1)
	if count > 0 {
		enc->drawPrimitives(.TriangleStrip, 0, 4, NS.UInteger(count))
	}
	enc->endEncoding()

	// blit the drawable texture into a shared-storage buffer (BGRA bytes per row)
	w, h := int(g.width), int(g.height)
	bpr := NS.UInteger(w * 4)
	buf_len := bpr * NS.UInteger(h)
	buf := g.device->newBufferWithLength(buf_len, {})
	if buf == nil {
		return false
	}
	blit := cb->blitCommandEncoder()
	blit->copyFromTexture(
		drawable->texture(), 0, 0, MTL.Origin{0, 0, 0}, MTL.Size{NS.UInteger(w), NS.UInteger(h), 1},
		buf, 0, bpr, bpr * NS.UInteger(h),
	)
	blit->endEncoding()
	cb->presentDrawable(cast(^MTL.Drawable)drawable)
	cb->commit()
	cb->waitUntilCompleted()

	src := buf->contentsAsSlice([]u8)
	rgba := make([]u8, w * h * 4, context.temp_allocator)
	for i in 0 ..< w * h {
		b, gg, r, a := src[i * 4 + 0], src[i * 4 + 1], src[i * 4 + 2], src[i * 4 + 3]
		rgba[i * 4 + 0] = r
		rgba[i * 4 + 1] = gg
		rgba[i * 4 + 2] = b
		rgba[i * 4 + 3] = a
	}
	ok := png_write(path, w, h, rgba)
	buf->release()
	clear_dynamic_array(&g.quads)
	return ok
}
