package ferro_ui

// Metal backend: the macOS twin of gfx_windows.odin (Direct3D 11). Validated in spike/macos/gfx and
// spike/macos/integrated before this file existed — same instanced-quad pipeline, same blend state,
// same texture-slot layout. `target` for gfx_init is the view's CAMetalLayer (as rawptr).

import "base:intrinsics"
import "core:fmt"
import "core:hash"
import "core:mem"
import "core:os"
import "core:strings"
import CF "core:sys/darwin/CoreFoundation"
import CG "core:sys/darwin/CoreGraphics"
import NS "core:sys/darwin/Foundation"
import ObjC "core:sys/darwin/ObjectiveC"
import MTL "vendor:darwin/Metal"
import CA "vendor:darwin/QuartzCore"

gpu_api_name :: "Metal"
CORE_LIBRARY :: "libferro.dylib"

METALLIB_BYTES :: #load(".generated/shaders.metallib")

Gfx :: struct {
	// D3D: device + immediate context + swapchain. Metal: device + command queue + CAMetalLayer.
	device:        ^MTL.Device,
	queue:         ^MTL.CommandQueue,
	layer:         ^CA.MetalLayer,
	pipeline:      ^MTL.RenderPipelineState, // D3D: vs + ps + input layout + rasterizer state in one object
	linear_sampler: ^MTL.SamplerState,
	point_sampler:  ^MTL.SamplerState,
	// Texture slots, mirroring the D3D SRVs. Metal has no SRV indirection: the texture is the view.
	atlas_tex:     ^MTL.Texture, // R8 font coverage, recreated wholesale on rebake
	icon_tex:      ^MTL.Texture,
	image_tex:     ^MTL.Texture,
	thumb_tex:     ^MTL.Texture,
	skin_tex:      ^MTL.Texture,
	alpha:         f32, // multiplies every quad's opacity (page transitions)
	offset_y:      f32, // shifts every quad (page transitions)
	width:         u32, // drawable size in physical pixels
	height:        u32,
	quads:         [dynamic]Quad,
	clip:          [4]f32,
	// Debug/verification seam: when set, the next frame that gets a drawable is also blit-copied
	// out and written to this path as a PNG (freed after writing). Set by the control socket's
	// "capture" op — macOS has no permissionless screen capture, but the UI can always read itself.
	capture_path:  string,
	capture_ok:    bool, // result of the most recent capture write (see gfx_capture_status)
}

// Loads the embedded .metallib. dispatch_data_create with a nil destructor copies the bytes, so the
// static `#load` data is safe to pass in.
metal_library_from_memory :: proc(device: ^MTL.Device, bytes: []u8) -> (library: ^MTL.Library, ok: bool) {
	data := CF.dispatch_data_create(raw_data(bytes), len(bytes), nil, nil)
	if data == nil {
		return nil, false
	}
	defer CF.Release(cast(CF.TypeRef)data)
	lib, err := device->newLibraryWithData(data)
	if lib == nil {
		desc := err->localizedDescription()
		fmt.eprintfln("metal: newLibraryWithData failed: %s", desc->odinString() if desc != nil else "(no error)")
		return nil, false
	}
	return lib, true
}

gfx_init :: proc(g: ^Gfx, target: rawptr) -> (ok: bool) {
	layer := cast(^CA.MetalLayer)target
	device := MTL.CreateSystemDefaultDevice()
	if device == nil {
		fmt.eprintln("metal: MTLCreateSystemDefaultDevice returned nil")
		return false
	}
	// The function follows the Cocoa "not alloc/new" rule: autoreleased. Keep it.
	g.device = device->retain()

	g.queue = g.device->newCommandQueue()
	if g.queue == nil {
		fmt.eprintln("metal: newCommandQueue failed")
		return false
	}

	g.layer = layer
	layer->setDevice(g.device)
	layer->setPixelFormat(.BGRA8Unorm)
	layer->setFramebufferOnly(true)
	// Content is tagged sRGB, matching how ferro's Windows colors land on screen. framebufferOnly
	// because nothing reads the drawable back.
	layer->setColorspace(CG.ColorSpaceCreateWithName(CG.ColorSpaceSRGB))
	// presentsWithTransaction=false: present as soon as rendering completes, don't wait for the next
	// CATransaction commit. displaySyncEnabled stays true: vsync on, matching D3D Present(1).
	layer->setPresentsWithTransaction(false)

	library, lib_ok := metal_library_from_memory(g.device, METALLIB_BYTES)
	if !lib_ok {
		return false
	}
	defer library->release()
	vs := library->newFunctionWithName(NS.AT("vs_main"))
	if vs == nil {fmt.eprintln("metal: no vs_main in metallib"); return false}
	defer vs->release()
	ps := library->newFunctionWithName(NS.AT("ps_main"))
	if ps == nil {fmt.eprintln("metal: no ps_main in metallib"); return false}
	defer ps->release()

	// D3D's input layout: six FLOAT4 attributes all in one instance-stepped buffer.
	vd := MTL.VertexDescriptor.alloc()->init()
	defer vd->release()
	attrs := vd->attributes()
	layouts := vd->layouts()
	for i in 0 ..< 6 {
		attr := attrs->objectAtIndexedSubscript(NS.UInteger(i))
		attr->setFormat(.Float4)
		attr->setOffset(NS.UInteger(i * 16))
		attr->setBufferIndex(1) // instance data goes in vertex buffer slot 1; slot 0 is the screen uniform
	}
	layout := layouts->objectAtIndexedSubscript(1)
	layout->setStride(size_of(Quad))
	layout->setStepRate(1)
	layout->setStepFunction(.PerInstance)

	pd := MTL.RenderPipelineDescriptor.alloc()->init()
	defer pd->release()
	pd->setVertexFunction(vs)
	pd->setFragmentFunction(ps)
	pd->setVertexDescriptor(vd)
	ca := pd->colorAttachments()->objectAtIndexedSubscript(0)
	ca->setPixelFormat(.BGRA8Unorm)
	// Exact D3D blend state: SrcAlpha/InvSrcAlpha for color, One/InvSrcAlpha for alpha, both additive.
	ca->setBlendingEnabled(true)
	ca->setSourceRGBBlendFactor(.SourceAlpha)
	ca->setDestinationRGBBlendFactor(.OneMinusSourceAlpha)
	ca->setRgbBlendOperation(.Add)
	ca->setSourceAlphaBlendFactor(.One)
	ca->setDestinationAlphaBlendFactor(.OneMinusSourceAlpha)
	ca->setAlphaBlendOperation(.Add)

	pipeline, err := g.device->newRenderPipelineStateWithDescriptor(pd)
	if pipeline == nil {
		desc := err->localizedDescription()
		fmt.eprintfln("metal: pipeline creation failed: %s", desc->odinString() if desc != nil else "(no error)")
		return false
	}
	g.pipeline = pipeline

	sd := MTL.SamplerDescriptor.alloc()->init()
	defer sd->release()
	sd->setMinFilter(.Linear)
	sd->setMagFilter(.Linear)
	sd->setMipFilter(.Linear)
	sd->setSAddressMode(.ClampToEdge)
	sd->setTAddressMode(.ClampToEdge)
	sd->setRAddressMode(.ClampToEdge)
	g.linear_sampler = g.device->newSamplerStateWithDescriptor(sd)
	sd->setMinFilter(.Nearest)
	sd->setMagFilter(.Nearest)
	sd->setMipFilter(.Nearest)
	g.point_sampler = g.device->newSamplerStateWithDescriptor(sd)
	if g.linear_sampler == nil || g.point_sampler == nil {
		fmt.eprintln("metal: sampler creation failed")
		return false
	}

	// Metal validates every declared texture binding at draw time (unlike D3D, which tolerates nil
	// slots), so each slot starts as a 1x1 white texture and atlases replace them on first upload.
	for slot in 0 ..< 5 {
		tex := gfx_make_texture(g, 1, 1)
		if tex == nil {
			fmt.eprintln("metal: placeholder texture creation failed")
			return false
		}
		white := [4]u8{255, 255, 255, 255}
		tex->replaceRegion(MTL.Region{{0, 0, 0}, {1, 1, 1}}, 0, &white[0], 4)
		switch slot {
		case 0: g.atlas_tex = tex
		case 1: g.icon_tex = tex
		case 2: g.image_tex = tex
		case 3: g.thumb_tex = tex
		case 4: g.skin_tex = tex
		}
	}
	// The font atlas is R8 coverage, the rest RGBA8; fix the placeholder format.
	gfx_set_atlas(g, []u8{255}, 1, 1)

	g.alpha = 1
	g.clip = NO_CLIP
	return true
}

// D3D Usage=.DEFAULT + UpdateSubresource maps to Metal's .Managed storage + replaceRegion.
// On Apple silicon managed memory is unified; Metal syncs CPU writes before use automatically.
gfx_make_texture :: proc(g: ^Gfx, width, height: u32) -> ^MTL.Texture {
	desc := MTL.TextureDescriptor.texture2DDescriptorWithPixelFormat(.RGBA8Unorm, NS.UInteger(width), NS.UInteger(height), false)
	desc->setUsage({.ShaderRead})
	desc->setStorageMode(.Managed)
	return g.device->newTextureWithDescriptor(desc)
}

gfx_ensure_texture :: proc(g: ^Gfx, tex: ^^MTL.Texture, width, height: u32) -> bool {
	if tex^ != nil && tex^->width() == NS.UInteger(width) {
		return true // the atlases are square fixed-size: correct width means the real atlas exists
	}
	new_tex := gfx_make_texture(g, width, height)
	if new_tex == nil {
		return false
	}
	if tex^ != nil {
		tex^->release()
	}
	tex^ = new_tex
	return true
}

texture_upload :: proc(g: ^Gfx, tex: ^MTL.Texture, x, y, width, height: int, rgba: []u8) {
	tex->replaceRegion(MTL.Region{{NS.UInteger(x), NS.UInteger(y), 0}, {NS.UInteger(width), NS.UInteger(height), 1}}, 0, raw_data(rgba), NS.UInteger(width * 4))
}

gfx_image_upload :: proc(g: ^Gfx, slot, width, height: int, rgba: []u8) {
	if width > IMAGE_CELL || height > IMAGE_CELL || !gfx_ensure_texture(g, &g.image_tex, IMAGE_ATLAS, IMAGE_ATLAS) {
		return
	}
	x, y := (slot % 2) * IMAGE_CELL, (slot / 2) * IMAGE_CELL
	texture_upload(g, g.image_tex, x, y, width, height, rgba)
}

// Copies a skin preview (at most SKIN_CELL x SKIN_CELL) into cell `slot` of the skin atlas.
gfx_skin_upload :: proc(g: ^Gfx, slot, width, height: int, rgba: []u8) {
	if width > SKIN_CELL || height > SKIN_CELL || !gfx_ensure_texture(g, &g.skin_tex, SKIN_ATLAS, SKIN_ATLAS) {
		return
	}
	per_row := SKIN_ATLAS / SKIN_CELL
	x, y := (slot % per_row) * SKIN_CELL, (slot / per_row) * SKIN_CELL
	texture_upload(g, g.skin_tex, x, y, width, height, rgba)
}

// Copies a thumbnail (at most THUMB_W x THUMB_H) into cell `slot` of the thumbnail atlas.
gfx_thumb_upload :: proc(g: ^Gfx, slot, width, height: int, rgba: []u8) {
	if width > THUMB_W || height > THUMB_H || !gfx_ensure_texture(g, &g.thumb_tex, THUMB_ATLAS, THUMB_ATLAS) {
		return
	}
	per_row := THUMB_ATLAS / THUMB_W
	x, y := (slot % per_row) * THUMB_W, (slot / per_row) * THUMB_H
	texture_upload(g, g.thumb_tex, x, y, width, height, rgba)
}

// Copies a `cell` x `cell` RGBA image into the icon atlas at grid position `slot`.
gfx_icon_upload :: proc(g: ^Gfx, slot, cell: int, rgba: []u8) {
	if !gfx_ensure_texture(g, &g.icon_tex, ICON_ATLAS, ICON_ATLAS) {
		return
	}
	per_row := ICON_ATLAS / cell
	x, y := (slot % per_row) * cell, (slot / per_row) * cell
	texture_upload(g, g.icon_tex, x, y, cell, cell, rgba)
}

// The font atlas is R8 (not RGBA) and immutable-style: recreate the texture on every rebake,
// exactly like D3D's Usage=.IMMUTABLE texture.
gfx_set_atlas :: proc(g: ^Gfx, pixels: []u8, width, height: u32) {
	if g.atlas_tex != nil {
		g.atlas_tex->release()
	}
	desc := MTL.TextureDescriptor.texture2DDescriptorWithPixelFormat(.R8Unorm, NS.UInteger(width), NS.UInteger(height), false)
	desc->setUsage({.ShaderRead})
	desc->setStorageMode(.Managed)
	tex := g.device->newTextureWithDescriptor(desc)
	if tex == nil {
		g.atlas_tex = nil
		fmt.eprintln("metal: font atlas texture creation failed")
		return
	}
	tex->replaceRegion(MTL.Region{{0, 0, 0}, {NS.UInteger(width), NS.UInteger(height), 1}}, 0, raw_data(pixels), NS.UInteger(width))
	g.atlas_tex = tex
}

gfx_shutdown :: proc(g: ^Gfx) {
	release :: proc(p: ^$T) {
		if p^ != nil {
			p^->release()
			p^ = nil
		}
	}
	release(&g.atlas_tex)
	release(&g.icon_tex)
	release(&g.image_tex)
	release(&g.thumb_tex)
	release(&g.skin_tex)
	release(&g.point_sampler)
	release(&g.linear_sampler)
	release(&g.pipeline)
	release(&g.queue)
	release(&g.device)
	delete(g.quads)
	g^ = {}
}

// Metal has no ResizeBuffers: the drawable size is a layer property. Called with the backing size
// (view frame * backingScaleFactor); the next frame picks up a drawable at the new size.
gfx_resize :: proc(g: ^Gfx, width, height: u32) {
	if g.layer == nil || width == 0 || height == 0 || (width == g.width && height == g.height) {
		return
	}
	g.width, g.height = width, height
	g.layer->setDrawableSize(NS.Size{NS.Float(width), NS.Float(height)})
}

// Instance buffer strategy: a fresh shared-storage MTLBuffer per frame (newBufferWithBytes) — the same
// access pattern as D3D's Map(WRITE_DISCARD): no synchronization, no aliasing of in-flight memory, and
// command-buffer completion releases it automatically. Cost is one small allocation per dirty frame,
// irrelevant for a render-on-demand UI. sync_interval is ignored: the CAMetalLayer vsyncs.
gfx_frame :: proc(g: ^Gfx, clear_color: Color, sync_interval: u32 = 1) {
	_ = sync_interval
	if g.device == nil || g.layer == nil || g.width == 0 {
		return
	}
	NS.scoped_autoreleasepool()

	drawable := g.layer->nextDrawable()
	if drawable == nil {
		clear_dynamic_array(&g.quads)
		return // minimized / occluded: nothing to draw into this frame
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

	if g.capture_path != "" {
		// The spike validated that framebufferOnly drawables still blit-copy fine. Synchronous
		// (waitUntilCompleted) because the reply the control client waits on goes out right
		// after this frame, and verification wants the file when it returns.
		w, h := int(g.width), int(g.height)
		bpr := NS.UInteger(w * 4)
		buf := g.device->newBufferWithLength(bpr * NS.UInteger(h), {})
		if buf != nil {
			blit := cb->blitCommandEncoder()
			blit->copyFromTexture(
				drawable->texture(), 0, 0, MTL.Origin{0, 0, 0}, MTL.Size{NS.UInteger(w), NS.UInteger(h), 1},
				buf, 0, bpr, bpr * NS.UInteger(h),
			)
			blit->endEncoding()
			cb->presentDrawable(cast(^MTL.Drawable)drawable)
			cb->commit()
			cb->waitUntilCompleted()
			pixels := buf->contentsAsSlice([]u8)
			rgba := make([]u8, w * h * 4, context.temp_allocator)
			for i in 0 ..< w * h {
				b, gg, r, a := pixels[i * 4 + 0], pixels[i * 4 + 1], pixels[i * 4 + 2], pixels[i * 4 + 3]
				rgba[i * 4 + 0] = r
				rgba[i * 4 + 1] = gg
				rgba[i * 4 + 2] = b
				rgba[i * 4 + 3] = a
			}
			g.capture_ok = png_write(g.capture_path, w, h, rgba)
			if !g.capture_ok {
				fmt.eprintfln("capture: could not write %s", g.capture_path)
			}
			buf->release()
			delete(g.capture_path)
			g.capture_path = ""
			clear_dynamic_array(&g.quads)
			return
		}
		// No buffer means no copy: the capture failed, it isn't still pending.
		g.capture_ok = false
		delete(g.capture_path)
		g.capture_path = ""
	}

	cb->presentDrawable(cast(^MTL.Drawable)drawable)
	cb->commit()
	clear_dynamic_array(&g.quads)
}

// Asks the next presented frame to write itself out as a PNG. The path is cloned; gfx_frame owns the clone.
gfx_capture_request :: proc(path: string) -> bool {
	if app.gfx.device == nil || app.gfx.width == 0 {
		return false
	}
	delete(app.gfx.capture_path)
	app.gfx.capture_path = strings.clone(path)
	app.gfx.capture_ok = false
	return true
}

// Where the queued capture stands, for the control reply: still queued (no drawable yet), or the
// outcome of the write. Before the first capture nothing is pending, so Done is the neutral answer.
gfx_capture_status :: proc() -> Capture_Status {
	if app.gfx.capture_path != "" {
		return .Pending
	}
	return .Done if app.gfx.capture_ok else .Failed
}

// --- minimal PNG writer: zlib "stored" blocks, validated byte-identical output in spike/macos/integrated ---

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

// Writes RGBA8 pixels as a PNG.
png_write :: proc(path: string, width, height: int, rgba: []u8) -> bool {
	row := width * 4
	raw := make([]u8, (row + 1) * height, context.temp_allocator)
	for y in 0 ..< height {
		copy(raw[y * (row + 1) + 1:], rgba[y * row:][:row])
	}

	zbuf := make([dynamic]u8, context.temp_allocator)
	append(&zbuf, 0x78, 0x01)
	pos := 0
	for pos < len(raw) {
		n := min(len(raw) - pos, 65535)
		final := u8(1) if pos + n == len(raw) else u8(0)
		append(&zbuf, final)
		append(&zbuf, u8(n & 0xff), u8(n >> 8), u8(~n & 0xff), u8((~n >> 8) & 0xff))
		for b in raw[pos:pos + n] {append(&zbuf, b)}
		pos += n
	}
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
	append(&ihdr, 8, 6, 0, 0, 0)
	png_chunk(&out, "IHDR", ihdr[:])
	png_chunk(&out, "IDAT", zbuf[:])
	png_chunk(&out, "IEND", nil)
	return os.write_entire_file(path, out[:]) == nil
}
