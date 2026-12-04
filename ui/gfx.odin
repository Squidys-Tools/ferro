package ferro_ui

import "core:fmt"
import win "core:sys/windows"
import d3d "vendor:directx/d3d11"
import d3dc "vendor:directx/d3d_compiler"
import dxgi "vendor:directx/dxgi"

SHADER_SOURCE :: #load("shaders.hlsl")

Quad :: struct {
	rect:   [4]f32,
	uv:     [4]f32,
	color:  Color,
	bcolor: Color,
	params: [4]f32,
	clip:   [4]f32,
}

NO_CLIP :: [4]f32{-1e9, -1e9, 1e9, 1e9}

Gfx :: struct {
	device:       ^d3d.IDevice,
	ctx:          ^d3d.IDeviceContext,
	swapchain:    ^dxgi.ISwapChain1,
	rtv:          ^d3d.IRenderTargetView,
	vs:           ^d3d.IVertexShader,
	ps:           ^d3d.IPixelShader,
	layout:       ^d3d.IInputLayout,
	instances:    ^d3d.IBuffer,
	instance_cap: int,
	globals:      ^d3d.IBuffer,
	blend:        ^d3d.IBlendState,
	raster:       ^d3d.IRasterizerState,
	sampler:      ^d3d.ISamplerState,
	point_sampler: ^d3d.ISamplerState,
	atlas_srv:    ^d3d.IShaderResourceView,
	icon_tex:     ^d3d.ITexture2D,
	icon_srv:     ^d3d.IShaderResourceView,
	image_tex:    ^d3d.ITexture2D,
	image_srv:    ^d3d.IShaderResourceView,
	thumb_tex:    ^d3d.ITexture2D,
	thumb_srv:    ^d3d.IShaderResourceView,
	skin_tex:     ^d3d.ITexture2D,
	skin_srv:     ^d3d.IShaderResourceView,
	alpha:        f32, // multiplies every quad's opacity (page transitions)
	offset_y:     f32, // shifts every quad (page transitions)
	width:        u32,
	height:       u32,
	quads:        [dynamic]Quad,
	clip:         [4]f32,
}

// Every quad goes through here so it picks up the current clip rectangle.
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

failed :: proc(hr: d3d.HRESULT) -> bool {
	return hr < 0
}

gfx_init :: proc(g: ^Gfx, hwnd: win.HWND) -> (ok: bool) {
	levels := [?]d3d.FEATURE_LEVEL{._11_0}
	if failed(d3d.CreateDevice(nil, .HARDWARE, nil, {.BGRA_SUPPORT}, &levels[0], len(levels), d3d.SDK_VERSION, &g.device, nil, &g.ctx)) {
		return false
	}

	dxgi_device: ^dxgi.IDevice
	g.device->QueryInterface(dxgi.IDevice_UUID, (^rawptr)(&dxgi_device))
	defer dxgi_device->Release()
	adapter: ^dxgi.IAdapter
	dxgi_device->GetAdapter(&adapter)
	defer adapter->Release()
	factory: ^dxgi.IFactory2
	adapter->GetParent(dxgi.IFactory2_UUID, (^rawptr)(&factory))
	defer factory->Release()

	// A blt-model swapchain costs one copy per frame, but unlike a flip swapchain it does not unbind and
	// rebind its buffers with DWM on every resize step.
	desc := dxgi.SWAP_CHAIN_DESC1 {
		Format      = .B8G8R8A8_UNORM,
		SampleDesc  = {Count = 1},
		BufferUsage = {.RENDER_TARGET_OUTPUT},
		BufferCount = 2,
		Scaling     = .STRETCH,
		SwapEffect  = .DISCARD,
		AlphaMode   = .IGNORE,
	}
	if failed(factory->CreateSwapChainForHwnd((^dxgi.IUnknown)(g.device), hwnd, &desc, nil, nil, &g.swapchain)) {
		return false
	}
	factory->MakeWindowAssociation(hwnd, {.NO_ALT_ENTER})

	vs_blob, ps_blob, errors: ^d3d.IBlob
	if failed(d3dc.Compile(raw_data(SHADER_SOURCE), len(SHADER_SOURCE), "shaders.hlsl", nil, nil, "vs_main", "vs_5_0", 0, 0, &vs_blob, &errors)) ||
	   failed(d3dc.Compile(raw_data(SHADER_SOURCE), len(SHADER_SOURCE), "shaders.hlsl", nil, nil, "ps_main", "ps_5_0", 0, 0, &ps_blob, &errors)) {
		if errors != nil {
			fmt.eprintln(string(([^]u8)(errors->GetBufferPointer())[:errors->GetBufferSize()]))
		}
		return false
	}
	defer vs_blob->Release()
	defer ps_blob->Release()
	g.device->CreateVertexShader(vs_blob->GetBufferPointer(), vs_blob->GetBufferSize(), nil, &g.vs)
	g.device->CreatePixelShader(ps_blob->GetBufferPointer(), ps_blob->GetBufferSize(), nil, &g.ps)

	elements := [?]d3d.INPUT_ELEMENT_DESC {
		{"RECT", 0, .R32G32B32A32_FLOAT, 0, 0, .INSTANCE_DATA, 1},
		{"UV", 0, .R32G32B32A32_FLOAT, 0, 16, .INSTANCE_DATA, 1},
		{"COLOR", 0, .R32G32B32A32_FLOAT, 0, 32, .INSTANCE_DATA, 1},
		{"BCOLOR", 0, .R32G32B32A32_FLOAT, 0, 48, .INSTANCE_DATA, 1},
		{"PARAMS", 0, .R32G32B32A32_FLOAT, 0, 64, .INSTANCE_DATA, 1},
		{"CLIP", 0, .R32G32B32A32_FLOAT, 0, 80, .INSTANCE_DATA, 1},
	}
	g.device->CreateInputLayout(&elements[0], len(elements), vs_blob->GetBufferPointer(), vs_blob->GetBufferSize(), &g.layout)

	globals_desc := d3d.BUFFER_DESC {
		ByteWidth      = 16,
		Usage          = .DYNAMIC,
		BindFlags      = {.CONSTANT_BUFFER},
		CPUAccessFlags = {.WRITE},
	}
	g.device->CreateBuffer(&globals_desc, nil, &g.globals)

	blend_desc: d3d.BLEND_DESC
	blend_desc.RenderTarget[0] = {
		BlendEnable           = true,
		SrcBlend              = .SRC_ALPHA,
		DestBlend             = .INV_SRC_ALPHA,
		BlendOp               = .ADD,
		SrcBlendAlpha         = .ONE,
		DestBlendAlpha        = .INV_SRC_ALPHA,
		BlendOpAlpha          = .ADD,
		RenderTargetWriteMask = u8(d3d.COLOR_WRITE_ENABLE_ALL),
	}
	g.device->CreateBlendState(&blend_desc, &g.blend)

	raster_desc := d3d.RASTERIZER_DESC {
		FillMode = .SOLID,
		CullMode = .NONE,
	}
	g.device->CreateRasterizerState(&raster_desc, &g.raster)

	sampler_desc := d3d.SAMPLER_DESC {
		Filter   = .MIN_MAG_MIP_LINEAR,
		AddressU = .CLAMP,
		AddressV = .CLAMP,
		AddressW = .CLAMP,
	}
	g.device->CreateSamplerState(&sampler_desc, &g.sampler)
	sampler_desc.Filter = .MIN_MAG_MIP_POINT
	g.device->CreateSamplerState(&sampler_desc, &g.point_sampler)

	// Icons live in one RGBA atlas, filled a cell at a time as they arrive from the core.
	icon_desc := d3d.TEXTURE2D_DESC {
		Width      = ICON_ATLAS,
		Height     = ICON_ATLAS,
		MipLevels  = 1,
		ArraySize  = 1,
		Format     = .R8G8B8A8_UNORM,
		SampleDesc = {Count = 1},
		Usage      = .DEFAULT,
		BindFlags  = {.SHADER_RESOURCE},
	}
	g.device->CreateTexture2D(&icon_desc, nil, &g.icon_tex)
	g.device->CreateShaderResourceView(g.icon_tex, nil, &g.icon_srv)
	// Theme background images: one atlas split into IMAGE_SLOTS quadrants.
	icon_desc.Width, icon_desc.Height = IMAGE_ATLAS, IMAGE_ATLAS
	g.device->CreateTexture2D(&icon_desc, nil, &g.image_tex)
	g.device->CreateShaderResourceView(g.image_tex, nil, &g.image_srv)
	// Screenshot and world thumbnails: fixed THUMB_W x THUMB_H cells.
	icon_desc.Width, icon_desc.Height = THUMB_ATLAS, THUMB_ATLAS
	g.device->CreateTexture2D(&icon_desc, nil, &g.thumb_tex)
	g.device->CreateShaderResourceView(g.thumb_tex, nil, &g.thumb_srv)
	// Skin previews: small pixel-art cells, sampled with the point sampler.
	icon_desc.Width, icon_desc.Height = SKIN_ATLAS, SKIN_ATLAS
	g.device->CreateTexture2D(&icon_desc, nil, &g.skin_tex)
	g.device->CreateShaderResourceView(g.skin_tex, nil, &g.skin_srv)
	g.alpha = 1
	g.clip = NO_CLIP
	return true
}

ICON_ATLAS :: 1536
IMAGE_ATLAS :: 2048
IMAGE_CELL :: 1024 // each theme image is scaled to fit one quadrant
IMAGE_SLOTS :: 4

gfx_image_upload :: proc(g: ^Gfx, slot, width, height: int, rgba: []u8) {
	if g.image_tex == nil || width > IMAGE_CELL || height > IMAGE_CELL {
		return
	}
	x, y := u32((slot % 2) * IMAGE_CELL), u32((slot / 2) * IMAGE_CELL)
	box := d3d.BOX{x, y, 0, x + u32(width), y + u32(height), 1}
	g.ctx->UpdateSubresource((^d3d.IResource)(g.image_tex), 0, &box, raw_data(rgba), u32(width * 4), 0)
}

THUMB_ATLAS :: 2048
THUMB_W :: 256
THUMB_H :: 144

SKIN_ATLAS :: 1024
SKIN_CELL :: 64

// Copies a skin preview (at most SKIN_CELL x SKIN_CELL) into cell `slot` of the skin atlas.
gfx_skin_upload :: proc(g: ^Gfx, slot, width, height: int, rgba: []u8) {
	if g.skin_tex == nil || width > SKIN_CELL || height > SKIN_CELL {
		return
	}
	per_row := SKIN_ATLAS / SKIN_CELL
	x, y := u32((slot % per_row) * SKIN_CELL), u32((slot / per_row) * SKIN_CELL)
	box := d3d.BOX{x, y, 0, x + u32(width), y + u32(height), 1}
	g.ctx->UpdateSubresource((^d3d.IResource)(g.skin_tex), 0, &box, raw_data(rgba), u32(width * 4), 0)
}

// Copies a thumbnail (at most THUMB_W x THUMB_H) into cell `slot` of the thumbnail atlas.
gfx_thumb_upload :: proc(g: ^Gfx, slot, width, height: int, rgba: []u8) {
	if g.thumb_tex == nil || width > THUMB_W || height > THUMB_H {
		return
	}
	per_row := THUMB_ATLAS / THUMB_W
	x, y := u32((slot % per_row) * THUMB_W), u32((slot / per_row) * THUMB_H)
	box := d3d.BOX{x, y, 0, x + u32(width), y + u32(height), 1}
	g.ctx->UpdateSubresource((^d3d.IResource)(g.thumb_tex), 0, &box, raw_data(rgba), u32(width * 4), 0)
}

// Copies a `cell` x `cell` RGBA image into the icon atlas at grid position `slot`.
gfx_icon_upload :: proc(g: ^Gfx, slot, cell: int, rgba: []u8) {
	if g.icon_tex == nil {
		return
	}
	per_row := ICON_ATLAS / cell
	x, y := u32((slot % per_row) * cell), u32((slot / per_row) * cell)
	box := d3d.BOX{x, y, 0, x + u32(cell), y + u32(cell), 1}
	g.ctx->UpdateSubresource((^d3d.IResource)(g.icon_tex), 0, &box, raw_data(rgba), u32(cell * 4), 0)
}

// Releases every GPU object, including the device, so the driver frees its memory. `gfx_init` brings it back.
gfx_shutdown :: proc(g: ^Gfx) {
	release :: proc(p: ^$T) {
		if p^ != nil {
			p^->Release()
			p^ = nil
		}
	}
	if g.ctx != nil {
		g.ctx->ClearState()
		g.ctx->Flush()
	}
	release(&g.atlas_srv)
	release(&g.icon_srv)
	release(&g.icon_tex)
	release(&g.image_srv)
	release(&g.image_tex)
	release(&g.thumb_srv)
	release(&g.thumb_tex)
	release(&g.skin_srv)
	release(&g.skin_tex)
	release(&g.point_sampler)
	release(&g.sampler)
	release(&g.raster)
	release(&g.blend)
	release(&g.globals)
	release(&g.instances)
	release(&g.layout)
	release(&g.ps)
	release(&g.vs)
	release(&g.rtv)
	release(&g.swapchain)
	release(&g.ctx)
	release(&g.device)
	delete(g.quads)
	g^ = {}
}

gfx_resize :: proc(g: ^Gfx, width, height: u32) {
	if g.swapchain == nil || width == 0 || height == 0 || (width == g.width && height == g.height && g.rtv != nil) {
		return
	}
	if g.rtv != nil {
		g.ctx->OMSetRenderTargets(0, nil, nil)
		g.rtv->Release()
		g.rtv = nil
	}
	g.swapchain->ResizeBuffers(0, width, height, .UNKNOWN, {})
	backbuffer: ^d3d.ITexture2D
	g.swapchain->GetBuffer(0, d3d.ITexture2D_UUID, (^rawptr)(&backbuffer))
	g.device->CreateRenderTargetView(backbuffer, nil, &g.rtv)
	backbuffer->Release()
	g.width, g.height = width, height
}

gfx_set_atlas :: proc(g: ^Gfx, pixels: []u8, width, height: u32) {
	if g.atlas_srv != nil {
		g.atlas_srv->Release()
	}
	desc := d3d.TEXTURE2D_DESC {
		Width      = width,
		Height     = height,
		MipLevels  = 1,
		ArraySize  = 1,
		Format     = .R8_UNORM,
		SampleDesc = {Count = 1},
		Usage      = .IMMUTABLE,
		BindFlags  = {.SHADER_RESOURCE},
	}
	data := d3d.SUBRESOURCE_DATA {
		pSysMem     = raw_data(pixels),
		SysMemPitch = width,
	}
	texture: ^d3d.ITexture2D
	g.device->CreateTexture2D(&desc, &data, &texture)
	g.device->CreateShaderResourceView(texture, nil, &g.atlas_srv)
	texture->Release()
}

gfx_frame :: proc(g: ^Gfx, clear_color: Color, sync_interval: u32) {
	if g.rtv == nil || g.device == nil {
		return
	}
	count := len(g.quads)
	if count > g.instance_cap {
		if g.instances != nil {
			g.instances->Release()
		}
		g.instance_cap = max(1024, count * 2)
		desc := d3d.BUFFER_DESC {
			ByteWidth      = u32(g.instance_cap * size_of(Quad)),
			Usage          = .DYNAMIC,
			BindFlags      = {.VERTEX_BUFFER},
			CPUAccessFlags = {.WRITE},
		}
		g.device->CreateBuffer(&desc, nil, &g.instances)
	}

	mapped: d3d.MAPPED_SUBRESOURCE
	if count > 0 && !failed(g.ctx->Map(g.instances, 0, .WRITE_DISCARD, {}, &mapped)) {
		copy(([^]Quad)(mapped.pData)[:count], g.quads[:])
		g.ctx->Unmap(g.instances, 0)
	}
	if !failed(g.ctx->Map(g.globals, 0, .WRITE_DISCARD, {}, &mapped)) {
		(^[4]f32)(mapped.pData)^ = {f32(g.width), f32(g.height), 0, 0}
		g.ctx->Unmap(g.globals, 0)
	}

	clear := clear_color
	g.ctx->OMSetRenderTargets(1, &g.rtv, nil)
	g.ctx->ClearRenderTargetView(g.rtv, &clear)
	viewport := d3d.VIEWPORT{0, 0, f32(g.width), f32(g.height), 0, 1}
	g.ctx->RSSetViewports(1, &viewport)
	g.ctx->RSSetState(g.raster)
	g.ctx->IASetPrimitiveTopology(.TRIANGLESTRIP)
	g.ctx->IASetInputLayout(g.layout)
	stride, offset := u32(size_of(Quad)), u32(0)
	g.ctx->IASetVertexBuffers(0, 1, &g.instances, &stride, &offset)
	g.ctx->VSSetShader(g.vs, nil, 0)
	g.ctx->VSSetConstantBuffers(0, 1, &g.globals)
	g.ctx->PSSetShader(g.ps, nil, 0)
	views := [5]^d3d.IShaderResourceView{g.atlas_srv, g.icon_srv, g.image_srv, g.thumb_srv, g.skin_srv}
	g.ctx->PSSetShaderResources(0, 5, &views[0])
	samplers := [2]^d3d.ISamplerState{g.sampler, g.point_sampler}
	g.ctx->PSSetSamplers(0, 2, &samplers[0])
	g.ctx->OMSetBlendState(g.blend, nil, 0xffffffff)
	if count > 0 {
		g.ctx->DrawInstanced(4, u32(count), 0, 0)
	}
	if g.swapchain->Present(sync_interval, {}) == DXGI_STATUS_OCCLUDED {
		win.SetTimer(app.hwnd, OCCLUDED_TIMER, 250, nil)
	}
	clear_dynamic_array(&g.quads)
}

DXGI_STATUS_OCCLUDED :: dxgi.HRESULT(0x087A0001)
OCCLUDED_TIMER :: 3
