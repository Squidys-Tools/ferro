// Metal backend for ferro's instanced-quad UI renderer — a line-for-line port of ui/gfx.odin (D3D11).
// Every field and procedure here has a D3D counterpart documented in comments; diff the two files
// when doing the real port.
package gfx_spike

import "base:intrinsics"
import "core:mem"
import "core:fmt"
import CF "core:sys/darwin/CoreFoundation"
import CG "core:sys/darwin/CoreGraphics"
import NS "core:sys/darwin/Foundation"
import ObjC "core:sys/darwin/ObjectiveC"
import MTL "vendor:darwin/Metal"
import CA "vendor:darwin/QuartzCore"

Color :: [4]f32

// Same memory layout as D3D's input layout: six float4 attributes, 96 bytes/vertex-instance.
Quad :: struct {
	rect:   [4]f32,
	uv:     [4]f32,
	color:  Color,
	bcolor: Color,
	params: [4]f32,
	clip:   [4]f32,
}

NO_CLIP :: [4]f32{-1e9, -1e9, 1e9, 1e9}

METALLIB_BYTES :: #load(".generated/shaders.metallib")

ICON_ATLAS :: 1024
IMAGE_ATLAS :: 2048
IMAGE_CELL :: 1024
IMAGE_SLOTS :: 4
THUMB_ATLAS :: 2048
THUMB_W :: 256
THUMB_H :: 144
SKIN_ATLAS :: 1024
SKIN_CELL :: 64

Gfx :: struct {
	// D3D: device + immediate context + swapchain. Metal: device + command queue + CAMetalLayer.
	device:        ^MTL.Device,
	queue:         ^MTL.CommandQueue,
	layer:         ^CA.MetalLayer,
	pipeline:      ^MTL.RenderPipelineState, // D3D: vs + ps + input layout + rasterizer state in one object
	linear_sampler: ^MTL.SamplerState,
	point_sampler:  ^MTL.SamplerState,
	// Texture slots, mirroring gfx.odin. Metal has no SRV indirection: the texture is the view.
	atlas_tex:     ^MTL.Texture, // R8 font coverage, immutable-style (recreated wholesale, never replaced regionally)
	icon_tex:      ^MTL.Texture,
	image_tex:     ^MTL.Texture,
	thumb_tex:     ^MTL.Texture,
	skin_tex:      ^MTL.Texture,
	// ferro's game mode drops the whole GPU device; keep everything releasable through `release()`.
	alpha:         f32,
	offset_y:      f32,
	width:         u32, // drawable size in physical pixels
	height:        u32,
	quads:         [dynamic]Quad,
	clip:          [4]f32,
	frame_index:   int, // for benchmarking/debugging
}

push_quad :: proc(g: ^Gfx, q: Quad) {
	q := q
	q.clip = g.clip
	if g.alpha < 1 {
		q.color.a *= g.alpha
		q.bcolor.a *= g.alpha
	}
	q.rect.y += g.offset_y
	append(&g.quads, q)
}

// Loads the embedded .metallib. `dispatch_data_create` with a nil destructor copies the bytes
// (DISPATCH_DATA_DESTRUCTOR_DEFAULT), so the static `#load` data is safe to pass in.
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

gfx_init :: proc(g: ^Gfx, layer: ^CA.MetalLayer) -> bool {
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
	// No color profile: content is tagged sRGB (see report — matches how ferro's Windows colors
	// land on screen). framebufferOnly=true because nothing reads the drawable back.
	if !cs_nil {
		layer->setColorspace(color_space_srgb())
	}
	// presentsWithTransaction=false: present as soon as rendering completes, don't wait for the
	// next CATransaction commit. For render-on-demand this is the lower-latency choice and does
	// not block the main run loop. displaySyncEnabled stays true (default): vsync on, matching
	// D3D Present(1).
	layer->setPresentsWithTransaction(false)

	library, ok := metal_library_from_memory(g.device, METALLIB_BYTES)
	if !ok {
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
	names := [6]string{"rect", "uv", "color", "bcolor", "params", "clip"}
	_ = names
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
	// The font atlas is R8 coverage, the rest RGBA8; fix the placeholder formats.
	gfx_set_atlas(g, []u8{255}, 1, 1)

	g.alpha = 1
	g.clip = NO_CLIP
	return true
}

color_space_srgb :: proc() -> CG.ColorSpaceRef {
	// kCGColorSpaceSRGB is a CFString constant in CoreGraphics. The returned object is
	// autoreleased-ish (Create rule: owned — but CAMetalLayer retains it; leak it deliberately,
	// it is a singleton in practice).
	return CG.ColorSpaceCreateWithName(CG.ColorSpaceSRGB)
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
		return true // ferro's atlases are square fixed-size: correct width means the real atlas exists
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

// Replace-whole-texture upload. offset in "pixels" of the atlas grid, mirroring gfx_icon_upload & friends.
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

gfx_skin_upload :: proc(g: ^Gfx, slot, width, height: int, rgba: []u8) {
	if width > SKIN_CELL || height > SKIN_CELL || !gfx_ensure_texture(g, &g.skin_tex, SKIN_ATLAS, SKIN_ATLAS) {
		return
	}
	per_row := SKIN_ATLAS / SKIN_CELL
	x, y := (slot % per_row) * SKIN_CELL, (slot / per_row) * SKIN_CELL
	texture_upload(g, g.skin_tex, x, y, width, height, rgba)
}

gfx_thumb_upload :: proc(g: ^Gfx, slot, width, height: int, rgba: []u8) {
	if width > THUMB_W || height > THUMB_H || !gfx_ensure_texture(g, &g.thumb_tex, THUMB_ATLAS, THUMB_ATLAS) {
		return
	}
	per_row := THUMB_ATLAS / THUMB_W
	x, y := (slot % per_row) * THUMB_W, (slot / per_row) * THUMB_H
	texture_upload(g, g.thumb_tex, x, y, width, height, rgba)
}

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

// Metal has no ResizeBuffers: the drawable size is a layer property. Call this when the backing
// size (view frame * backingScaleFactor) changes; the next frame picks up a drawable at the new
// size. Returns true when the size actually changed.
gfx_resize :: proc(g: ^Gfx, width, height: u32) -> bool {
	if width == 0 || height == 0 || (width == g.width && height == g.height) {
		return false
	}
	g.width, g.height = width, height
	g.layer->setDrawableSize(NS.Size{NS.Float(width), NS.Float(height)})
	return true
}

// Instance buffer strategy: a fresh shared-storage MTLBuffer per frame (newBufferWithBytes).
// This is the same access pattern as D3D's Map(WRITE_DISCARD): no synchronization needed, no
// aliasing of in-flight memory, and command-buffer completion releases it automatically.
// Cost is one small allocation per dirty frame, irrelevant for a render-on-demand UI.
// (The perf demo measures 10k-quad frames; see report for numbers.)
gfx_frame :: proc(g: ^Gfx, clear_color: Color) {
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
	// D3D cull mode NONE is the default in Metal too, but set it explicitly for clarity.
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
	cb->presentDrawable(cast(^MTL.Drawable)drawable)
	cb->commit()
	g.frame_index += 1
	clear_dynamic_array(&g.quads)
}

// Benchmark helper: like gfx_frame but waits for completion and reports GPU time.
gfx_frame_timed :: proc(g: ^Gfx, clear_color: Color) -> (cpu_ms, gpu_ms: f64) {
	if g.device == nil || g.layer == nil || g.width == 0 {
		return 0, 0
	}
	NS.scoped_autoreleasepool()
	drawable := g.layer->nextDrawable()
	if drawable == nil {
		clear_dynamic_array(&g.quads)
		return 0, 0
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
	cb->presentDrawable(cast(^MTL.Drawable)drawable)
	t0 := NS.Date.date()->timeIntervalSince1970()
	cb->commit()
	cb->waitUntilCompleted()
	cpu_ms = f64((NS.Date.date()->timeIntervalSince1970() - t0) * 1000)
	gpu_ms = f64((cb->GPUEndTime() - cb->GPUStartTime()) * 1000)
	clear_dynamic_array(&g.quads)
	return cpu_ms, gpu_ms
}
