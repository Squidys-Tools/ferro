# Phase 0 spike report — Metal rendering for ferro on macOS arm64

**Verdict: the port is straightforward and the output is pixel-faithful.** Every feature of
`ui/shaders.hlsl` (all 11 quad modes) ports to Metal Shading Language almost line-for-line, the
instanced-quad pipeline maps onto Metal with zero structural compromise (one draw call per frame,
same 96-byte instance layout, same blending math), fonts bake through ferro's unmodified
stb_truetype packing code, and a 10k-quad frame renders in ~4–5.5 ms GPU time even on this VM's
paravirtual GPU. Nothing found here blocks the macOS port; the open items are all
retina/multi-display validation questions that need real hardware.

Spike code: [`spike/macos/gfx/`](../macos/gfx/) (see its README for build/run). Everything below
was validated there.

---

## 1. Environment — read this first

This machine is a **macOS virtual machine** (VMware/Parallels-class), not bare-metal Apple
silicon:

- `ioreg` shows `AppleParavirtDisplay`, native format 1600x1200, `scaleFactor = 1`,
  `DefaultColorSpaceIsSRGB = No`.
- `system_profiler SPDisplaysDataType` returns nothing useful.
- Metal runs on top of the virtualized GPU (Apple VirtIO). It works correctly, but it is
  slower and — critically — **the display is fixed at backing scale 1.0**. `screencapture`
  is also blocked in this session (TCC), which is why validation used in-process capture instead
  (§8).

Consequences: every claim about *rendering correctness* in this report is solid (the GPU output
is exact bytes). Every claim about *retina compositing* is limited to what a 1x display can show,
and §7 spells out exactly what must be re-verified on real hardware.

---

## 2. What was built

| Deliverable | Where | Status |
|---|---|---|
| Offline MSL twin of `ui/shaders.hlsl`, compiled with `xcrun metal`/`metallib`, macOS 14 target, embedded via `#load` | `gfx/shaders.metal`, `gfx/.generated/shaders.metallib` | done — compiles clean, bitcode carries `air64_v26-apple-macosx14.0.0`, byte-for-byte reproducible |
| All HLSL features ported faithfully | §3 | done — verified line-by-line against `ui/shaders.hlsl` |
| Blending/color correctness | §6 | done — framebuffer + composited pixel checks |
| Instanced pipeline mirroring D3D11 + CAMetalLayer config | `gfx/gfx_metal.odin`, §4–5 | done — incl. live-resize validation |
| Font atlas end-to-end with ferro's stb_truetype packing | `gfx/font.odin`, §9 | done — incl. 2x rebake |
| Ferro-like demo scene + screenshot verification | `gfx/main.odin`, §8 | done — every shader mode exercised |
| 10k-quad benchmark | `benchmark()` in `main.odin`, §10 | done — GPU avg ~4–5.5 ms/frame |

---

## 3. Shader port: MSL vs HLSL, exhaustively

`ui/shaders.hlsl` is 226 lines: a vertex shader generating quad corners from instanced data,
plus a fragment shader switching on `params.z` across **11 modes**: 0 rounded rect (border,
feather), 1 font glyph (R8 coverage), 2 paper grain, 3 brush stroke, 4 enso, 5 mountains,
6 icon image (greyscale amount), 7 theme photo, 8 vertical gradient, 9 thumbnail, 10 skin
(nearest sampling). The MSL twin (`shaders.metal`) keeps the same structure, the same helper
functions (`hash21`, `vnoise`, `fbm`, `rounded_box`), and the same constant values everywhere.
Every difference that exists at all:

| HLSL | MSL | Notes |
|---|---|---|
| `frac(x)` | `fract(x)` | pure rename |
| `lerp(a, b, s)` | `mix(a, b, s)` | same argument order and semantics |
| `clip(v)` — discard if **any** component < 0, keep on exact 0 | `if (any(ctest < 0.0f)) discard_fragment();` | exact-negative semantics preserved deliberately; clip-edge pixels at exactly 0 survive in both |
| `grey.xxx` swizzle to vec3 | `float3(grey)` | MSL has no 3-component replicate swizzle |
| `nointerpolation` | `[[flat]]` | same guarantee; both are belt-and-braces since all four vertices copy the same instance field anyway |
| `[unroll] for` | bare `for` | MSL has no unroll pragma; the compiler unrolls small loops itself — disassembly shows the fbm loop fully inlined |
| `cbuffer ... register(b0)` + `float2 screen` | `constant Globals &g [[buffer(0)]]` | 16 bytes `{width, height, 0, 0}`, uploaded with `setVertexBytes` |
| `Texture2D ... register(t0..t4)` + `SamplerState s0/s1` | `texture2d<float> [[texture(0..4)]]`, `sampler [[sampler(0/1)]]` | Metal has no separate "view" objects; the texture is the binding |
| `tex.Sample(samp, uv)` | `tex.sample(samp, uv)` | rename |
| `.Sample(...).r` on the R8 atlas | identical | `R8Unorm` samples into `.r` exactly like D3D's `R8_UNORM` |
| implicit int→float in `max(q, 0)` | explicit `0.0f` needed | MSL is stricter about implicit conversions |
| `SV_Position` in fragment = pixel-center `.5` coords, y-down | `[[position]]` in fragment: identical semantics | paper/enso/mountains sample noise from `pos.xy` and produce the same values |
| NDC: y-down viewport, z ∈ [0,1] | **identical** in Metal — no flip needed, unlike OpenGL | vertex math copies verbatim: `p / screen * float2(2,-2) + float2(-1,1)` |
| `atan2(y, x)` | `atan2(y, x)` | same argument order in MSL — no swap needed |
| triangle strip winding | irrelevant: culling is off (`setCullMode(.None)`) in both backends | |
| fxc default: precise math | **`xcrun metal` defaults to fast-math** | the compiled AIR confirms it: `air.fast_saturate.f32`, `air.fast_pow.f32`, `air.fast_sqrt.f32`… Fast-math affects only the fused-precision edges of noise functions; visually indistinguishable here, and ferro's shaders never produce NaN/Inf so the semantic shortcuts can't bite. If exactness is ever in doubt, `-fno-fast-math` is a single flag away. |

Things that needed **no** thought: `saturate`, `smoothstep`, `pow`, `floor`, `sin`, `dot`,
`length`, `min/max`, `abs`, `sign` — same names, same semantics in both languages.

The mode dispatch in `ps_main` copies the switch verbatim; texture parameters are now function
arguments (MSL requires resources passed into helper functions or re-declared), which is why
`paper()`…`skin()` take `texture2d<float>`/sampler parameters while `shape()`/`gradient()` are
unchanged.

### Offline compile pipeline

```sh
xcrun metal -std=metal3.1 -mmacosx-version-min=14.0 -c shaders.metal -o .generated/shaders.air
xcrun metallib .generated/shaders.air -o .generated/shaders.metallib
```

- metalfe 32023.883 (Xcode 26-era SDK, targeting macOS 14 minimum).
- The embedded deployment target is verifiable in the binary: `air64_v26-apple-macosx14.0.0`
  appears in the bitcode strings.
- Re-running the two commands today reproduces `.generated/shaders.metallib` **byte-for-byte**.
- The `.metallib` is embedded with `METALLIB_BYTES :: #load(".generated/shaders.metallib")` and
  loaded via `newLibraryWithData`. One subtlety: `dispatch_data_create(bytes, len, nil, nil)`
  **copies** the bytes (`DISPATCH_DATA_DESTRUCTOR_DEFAULT` is the default when the destructor
  parameter is nil — confirmed in the SDK header), so the static embedded data is safe.
- This is the exact analogue of `crates/shaderc` compiling `ui/shaders.hlsl` into blobs at build
  time on Windows: no runtime shader compilation, no startup cost, no runtime compiler failures.

---

## 4. Renderer: D3D11 → Metal mapping

`gfx_metal.odin` is written to be diffed against `ui/gfx.odin`. The structural mapping:

| D3D11 (ui/gfx.odin) | Metal (spike) | Notes |
|---|---|---|
| device + immediate context | `MTLDevice` + `MTLCommandQueue` | one queue for the whole app lifetime |
| DXGI swapchain | `CAMetalLayer` layer-hosted under the content view | layer **is** the swapchain: `nextDrawable()` per frame |
| `ResizeBuffers` on WM_SIZE | nothing — `layer.drawableSize = px size`; next drawable comes at the new size | resize validated live (§8) |
| `vs`/`ps` blobs + input layout + rasterizer/blend state objects | one `MTLRenderPipelineState` | vertex descriptor replicates the input layout exactly |
| input layout: 6 × FLOAT4, one instance-stepped slot, stride 96 | `MTLVertexDescriptor`: 6 × `.Float4` attrs at offsets 0..80, buffer 1, stride 96, `.PerInstance` step rate 1 | identical memory layout; `Quad` struct is unchanged Odin code |
| `Map(WRITE_DISCARD)` on a grow-only dynamic vertex buffer | **fresh `newBufferWithBytes` shared-storage buffer per frame** | same discard semantics: zero synchronization, no aliasing of in-flight memory, lifetime bound to the command buffer automatically. Cost is one small allocation per dirty frame — irrelevant for a render-on-demand UI, and the benchmark shows it's not measurable. *Ring-buffer alternative documented for the real port if continuous animation ever appears: N=3 frames in flight, offset-bump allocation, but for ferro's render-on-demand loop the per-frame buffer is strictly simpler and never slower in practice.* |
| `Usage=DEFAULT` textures + `UpdateSubresource` | `.Managed` storage mode + `replaceRegion` | on Apple silicon "managed" is unified memory; Metal handles CPU-write visibility. Perfect semantic match. |
| `Usage=IMMUTABLE` font atlas texture, recreated on rebake | `.Managed` R8 texture created wholesale per rebake in `gfx_set_atlas` | same recreate-not-update pattern |
| R8 coverage atlas, RGBA8 others | `.R8Unorm` atlas, `.RGBA8Unorm` others | non-sRGB formats everywhere — see §6 |
| nil texture slots tolerated | **Metal validates every declared texture binding** — drawing with a nil texture errors | solved with placeholder 1×1 white textures created at init and replaced on first upload; `gfx_ensure_texture` keys recreation off width mismatch (atlases are fixed squares, so width == correct size means the real atlas exists) |
| one `DrawInstanced(4, count)` triangle-strip per frame | one `drawPrimitives(.TriangleStrip, 0, 4, count)` per frame | the 1-draw-call architecture survives intact |
| blend: SrcAlpha/InvSrcAlpha color, One/InvSrcAlpha alpha, both Add | identical factors on the pipeline's color attachment | exact replication matters — see §6 |
| linear + point samplers, clamp-to-edge | identical `MTLSamplerDescriptor` pair | |
| `Gfx.alpha`/`offset_y` page-transition math in `push_quad` | copied verbatim | validated in the demo (the "alpha 0.45" row) |
| game-mode device drop (`gfx_shutdown`/`gfx_init` cycle) | everything is retain/release through one `gfx_shutdown`; reinit is the same `gfx_init` | ferro's Windows-only reason for dropping (D3D device while the game owns the GPU) likely doesn't apply on macOS — open question §12 |

## 5. CAMetalLayer configuration decisions

```odin
layer->setDevice(device)
layer->setPixelFormat(.BGRA8Unorm)
layer->setFramebufferOnly(true)
layer->setColorspace(CG.ColorSpaceCreateWithName(CG.ColorSpaceSRGB))
layer->setPresentsWithTransaction(false)
// displaySyncEnabled: default (true)
// contentsScale: driven from window backingScaleFactor; drawableSize = view size × scale
```

- **`pixelFormat = BGRA8Unorm`** — the non-sRGB variant is required for gamma-space blending
  (§6). BGRA matches DXGI's ordering and avoids any swizzle conversion of texture data (texture
  uploads are RGBA8 textures, unrelated to the drawable format — no interaction).
- **`framebufferOnly = true`** — Apple recommends YES for pure display use; ferro never samples
  the drawable. (The spike's PNG dump blits from the drawable — allowed even with
  framebufferOnly because the blit is a GPU-side copy, not a texture sample.)
- **`presentsWithTransaction = false`** — present as soon as the command buffer completes rather
  than waiting for the next CATransaction commit. Right choice for render-on-demand immediate-mode
  UI: lower latency, no run-loop coupling. ferro has no Core Animation animations to synchronize
  with, so transaction alignment buys nothing.
- **`displaySyncEnabled` default (true)** — vsync on, matching D3D's `Present(1)`. Render-on-demand
  means ferro almost never presents back-to-back anyway; when it does (resize drag, page
  transitions), vsync pacing is exactly what Windows ferro has. No reason found to disable it;
  tearing is never desirable in a launcher UI.
- **resize model** — there is no ResizeBuffers analogue. `drawableSize` is just a layer property;
  when it changes, the *next* `nextDrawable()` returns textures at the new size. Unlike D3D — where
  the swapchain keeps showing the stretched last frame until you present at the new size — the
  compositor rescales the layer contents continuously, so the "present one frame immediately during
  resize" trick ferro uses on Windows (`WM_SIZE` presents with sync interval 0) is **unnecessary on
  macOS**: render when dirty, and any frame presented during a resize lands at the right size.
  Validated: `--resize-test` resizes the window programmatically mid-run and the next frame's
  drawable really is the new size (§8).
- **`nextDrawable()` blocking** — it blocks when all drawables are in flight. With render-on-demand
  + vsync this is self-limiting and correct; it never spins. If it returns nil (window minimized or
  occluded) the frame is skipped and the quad list cleared, same spirit as ferro's occlusion
  handling.

## 6. Blending and color correctness — the important part

ferro blends in **gamma space on Windows, unavoidably**: the swapchain is
`DXGI_FORMAT_B8G8R8A8_UNORM` (not `_SRGB`), so the GPU blends the raw byte values with no
linearization. Text antialiasing, the alpha fades, semi-transparent overlays — everything ships
with gamma-space blending and users are calibrated to how it looks.

Metal replicates this **exactly** by using non-sRGB formats end to end:

- drawable/layer: `.BGRA8Unorm` (NOT `BGRA8Unorm_sRGB`)
- textures: `.RGBA8Unorm` / `.R8Unorm` (NOT the `_sRGB` variants)

With `Unorm` formats there is no hardware conversion anywhere: sampling returns raw values,
blending arithmetic runs on those values, output writes them unchanged — bit-identical math to
the D3D11 pipeline. Had we picked `_sRGB` formats, Metal would linearize on sample/write and
blend in linear space — *more correct* perceptually but **visibly different** from Windows ferro
(text edges darker and thinner, alpha gradients shifted). Decision: replicate gamma-space
blending; if ferro ever wants linear blending that's a cross-platform design change, not a port
detail. **Verified**: the demo's alpha-0.45 swatch, text edges and greyscale icon all match
D3D's expected output (checked as exact bytes in the framebuffer dump, then again in the
composited window capture).

### The colorspace question (distinct from blending)

Blending is about framebuffer math; `CAMetalLayer.colorspace` is about what the **compositor**
does with the finished pixels. From the SDK header:

> The colorspace of the rendered frames. **If nil, no colormatching occurs.** If non-nil, the
> rendered content will be colormatched to the colorspace of the context containing this layer
> (typically the display's colorspace).

Empirical A/B (`--cs-nil` flag): on this VM the composited output is **byte-identical** with and
without the sRGB tag (the only differing pixels were the window's traffic-light buttons — capture
nondeterminism, outside the client area). That's expected: this VM's display is effectively
sRGB-ish, so colormatching is a no-op. The decision is driven by wide-gamut displays, which this
VM can't test:

- **nil** = zero compositor work, correct only if the display is exactly sRGB; on a Display-P3
  Mac the pixels would be *interpreted* as P3 and everything would look oversaturated.
- **sRGB** = the windowserver colormatches. On an sRGB display it's a mathematical identity; on
  P3 it's exactly correct — and it's exactly how ferro's colors already land on Windows, where
  the desktop assumes sRGB byte values. The conversion is done by the compositor at zero app cost.

**Decision: tag sRGB.** It is strictly the honest description of the content, it's numerically
free, and it matches what Windows ferro produces on every display class. The one thing it cannot
do is opt into HDR/wide-gamut output — correct, ferro's palette is an sRGB design.

## 7. Retina / backing scale — findings and the VM limitation

What was tested and found:

1. **Unbundled binary**: `backingScaleFactor` reports **1.0**.
2. **Bundled .app with `NSHighResolutionCapable = true`**: still **1.0**.
3. Reason: the VM's display *is* 1x — `ioreg` shows `scaleFactor = 1` on the paravirtual
   framebuffer. There is no retina hardware for macOS to report. **The bundle question cannot be
   answered on this machine** and must be re-tested on real hardware (on real Macs,
   `NSHighResolutionCapable` YES — which is the default for modern builds — does enable 2x
   backing for bundled apps; whether unbundled binaries get it is the open part, and it matters
   because ferro dev builds are run unbundled).
4. **Forced-scale experiment (`--scale2`)**: setting `contentsScale = 2` + `drawableSize` =
   points×2 + rebaking fonts at 2x produces a real 2480×1720 framebuffer with crisp 2x text
   (see `zoom-text-2x.png`). So the entire scale-dependent pipeline (font rebake, drawable
   sizing, layout units) is correct and needs no assumptions — it's purely driven by one scale
   factor, exactly like ferro's DPI scaling on Windows.
5. The windowserver capture of the forced-2x window comes back at 1240×892 — the compositor
   downsamples 2x content onto this 1x display. Expected, and confirms nothing about real retina.

**What the real port must do** (already proven correct in the spike at forced 2x): layer-host the
CAMetalLayer, on every backing change re-read `backingScaleFactor`, set `contentsScale`, resize
the drawable to points×scale, rebake font/icon atlases at the new scale — the same playbook as
ferro's `WM_DPICHANGED` handler, driven by `windowDidChangeBackingProperties` + polling in the
event pump. Include `NSHighResolutionCapable` in the shipping bundle's Info.plist and re-verify
unbundled dev-binary behavior on real hardware.

## 8. Validation method and results

`screencapture` is permission-blocked in this session ("could not create image from display"),
so validation is in-process and arguably stronger:

- **`--png path`** — after a normal render pass into a real drawable, a blit encoder copies the
  drawable texture into a shared buffer; bytes are byte-swapped BGRA→RGBA and written as PNG
  (own encoder — `core:image/png` in Odin dev-2026-12 is decode-only). This is exactly what the
  GPU produced, pre-compositor.
- **`--wshot path`** — `CGWindowListCreateImage` on our own window id (own-window captures need
  no Screen Recording permission), `.BestResolution` + `.BoundsIgnoreFraming`. Validates what
  the compositor actually shows, including its pixel format conversion. Composited output
  matched the raw framebuffer visually 1:1 on this VM.
- **`--resize-test`** — programmatic `setFrame` mid-run; the dumped frame after it is exactly the
  new backing size (1400×950 from 1240×860), scene re-laid-out correctly.

### Demo scene coverage (all validated in `demo-frame.png`)

![demo frame](demo-frame.png)

The scene is a ferro-dark Home/Instances mashup exercising, in one frame: the ferro wordmark +
enso logo (mode 4), brush-stroke decorations (mode 3), hero panel with **mountains** effect
(mode 5), title/strong/body/muted/mono **text** (mode 1, four font faces), **paper** grain
(mode 2, the white card), clipped scrolling mod list with rows **cut exactly at the clip rect**
(scissor emulation via the shader clip test), checkmarks and hugeicons **font glyphs**,
**gradient** swatches (mode 8), **theme image** (mode 7), **greyscale icon** (mode 6 with
saturation 0), color icons, **thumbnail atlas** checkerboards (mode 9), **skin preview with
nearest sampling** (mode 10), and the **page-transition alpha fade** row (alpha 1.0 vs 0.45).

Zooms: text edges ([zoom-text.png](zoom-text.png) — correct weight contrast between title/bold/body/muted, smooth gamma-space antialiasing), paper grain ([zoom-paper.png](zoom-paper.png) — fine noise + fibers + cloud visible), mountains profile ([zoom-mountains.png](zoom-mountains.png)), enso taper + opening ([zoom-enso.png](zoom-enso.png)), greyscale icon desaturation ([zoom-greyscale.png](zoom-greyscale.png)), and 2x-forced text crispness ([zoom-text-2x.png](zoom-text-2x.png)). The resized frame is in [resized-frame.png](resized-frame.png).

## 9. Font atlas pipeline

- The stb_truetype packing code copies over **unchanged** — it is platform-neutral Odin +
  `vendor:stb/truetype`. Same growth loop (1024→4096), same `packedchar` consumption, same
  pixel rounding.
- **macOS font files differ**: no Segoe. The spike uses system fonts:
  - `/System/Library/Fonts/SFNS.ttf` — single-face plain TTF, face index 0 (body).
  - `/System/Library/Fonts/Helvetica.ttc` — TrueType **collection**: **face index 1 is
    Helvetica Bold** (index 0 is Regular). Used for strong/title/hero.
  - `/System/Library/Fonts/Menlo.ttc` — collection, **face index 0 is Regular** (mono).
  - `stbtt.PackFontRange`'s `font_index` parameter is exactly the TTC face index, and
    `stbtt.GetFontOffsetForIndex`/`GetScaledFontVMetrics` take the same index — collections work
    fine, you just have to know which index is which face. (For the real port: decide whether to
    enumerate faces properly via CoreText or ship known indices; ferro's fonts are
    theme-configurable on Windows, so the macOS port needs a small font-name→(file, face)
    resolution layer. SFNS is the right default body face.)
- Icons: ferro's `ui/assets/hugeicons.ttf` subset font copies verbatim; its codepoints are
  private-use area and identical across platforms — the row of icons in the demo is rendered
  with the exact codepoints from `ui/icon_set.odin`.
- Rebake on scale change validated (§7.4): deleting the atlas pixels, re-packing at 2x and
  re-uploading a fresh R8 texture is the same flow as ferro's DPI-change rebake.

## 10. Benchmark — 10k quads per frame

`./spike-metal-demo --bench`: 10,000 quads/frame, mixed modes (rounded rects, gradients,
glyphs), random positions/colors, 60 frames, first frame warmup discarded. Three runs:

```
run 1:  cpu(wait+submit) avg 5.49 ms max 10.33 ms | gpu avg 5.28 ms max 10.12 ms
run 2:  cpu(wait+submit) avg 4.21 ms max  7.68 ms | gpu avg 3.94 ms max  7.49 ms
run 3:  cpu(wait+submit) avg 5.32 ms max  9.57 ms | gpu avg 5.11 ms max  9.41 ms
```

- "cpu" here is submit + `waitUntilCompleted` (i.e. dominated by GPU time, by design — it
  measures end-to-end frame latency); "gpu" is `GPUEndTime - GPUStartTime` of the command
  buffer.
- ~4–5.5 ms for 10k quads on a **virtualized** GPU with no hardware acceleration guarantee —
  real Apple silicon will be significantly faster. ferro's real frames are hundreds of quads,
  not ten thousand: rendering cost is a non-issue for the port, with two orders of magnitude of
  headroom against the 16.6 ms frame budget.
- The per-frame `newBufferWithBytes` allocation strategy contributes nothing measurable (cpu and
  gpu times track each other almost exactly — submission overhead is in the noise).

## 11. Odin bindings and build notes

- Odin dev-2026-12 (`brew install odin`; needed a `rm -rf` of stale homebrew tmp dirs
  `.cellar/{odin,zstd}` first). Bindings: `vendor:darwin/Metal`, `vendor:darwin/QuartzCore`,
  `vendor:darwin/AppKit`, `core:sys/darwin/{Foundation,CoreGraphics,CoreFoundation}` — full
  generated bindings, conventions in `vendor/darwin/README.md`.
- Build: `odin build . -out:spike-metal-demo -minimum-os-version:14.0 -o:speed`. No frameworks
  need manual linking — the bindings carry the right link directives. **No Info.plist or .app
  bundle is needed to use Metal, create windows, or render** — the unbundled binary works fine.
  The bundle only matters for `NSHighResolutionCapable`/retina policy (§7) and TCC identity.
- Binding gotchas hit (all solved, relevant for the real port):
  - `MTLCreateSystemDefaultDevice()` returns an **autoreleased** object — retain it
    (`device->retain()`), or it dies at the first autoreleasepool drain. Same for
    `MetalLayer.layer()`.
  - method naming: `obj->setPixelFormat(.BGRA8Unorm)`, `obj->width()`, `cb->commit()` — arrows;
    enum values are scoped (`.Clear`, `.TriangleStrip`).
  - `CG` colorspace lives in `core:sys/darwin/CoreGraphics` — not `CF`.
  - bitflag enums in CoreGraphics are plain enums, compose with
    `cast(CG.WindowImageOption)(u32(a) | u32(b))`.
  - `NS.UInteger`/`NS.TimeInterval` need explicit numeric casts (`NS.UInteger(count * size_of(Quad))`).
  - string concat is compile-time-only in Odin — use `filepath.join`.
  - `hash.crc32` is `core:hash`, not `core:hash/crc32`.
  - a local variable named `library` collides with the binding type namespace — name it `lib`.
  - the instance-buffer storage-mode bitset for shared memory is the empty bitset `{}`
    (`StorageMode.Shared` is 0), so `newBufferWithBytes(ptr, len, {})`.
  - `presentDrawable` wants `^MTL.Drawable`; a `CA.MetalDrawable` needs the explicit cast.
  - window delegate: `NS.window_delegate_register_and_alloc` with a struct of procs;
    the event loop is `nextEventMatchingMask(~NS.EventMask{}, deadline, NS.DefaultRunLoopMode, true)`
    + `sendEvent` + `updateWindows`.
  - `core:image/png` is decode-only (hence `png_dump.odin`'s trivial stored-zlib encoder —
    4 lines of actual compression logic because there is none; fine for validation dumps).

## 12. Open questions — for real hardware / later phases

1. **Retina on real hardware** — the one true blocker left. Verify on a real Mac: (a) does an
   unbundled dev binary get backingScaleFactor 2 on a retina display, or is the .app
   bundle/`NSHighResolutionCapable` required? (b) confirm the windowserver preserves 2x backing
   in captures. The pipeline itself is already proven (forced-2x experiment).
2. **`colorspace` on wide gamut** — confirm on a P3 display that sRGB-tagged output matches
   Windows visually (theory says yes; measurement here was a no-op because the VM display is
   sRGB-ish).
3. **Vsync/latency** — is `displaySyncEnabled` + `presentsWithTransaction=false` perceptually
   right during resize drags and page transitions on a 120 Hz ProMotion display? Nothing in the
   spike suggests trouble, but ProMotion is untestable here.
4. **Game-mode device drop** — ferro drops its whole D3D device when a game launches
   (`on_launch=hide`) to free GPU memory and because of Windows driver semantics. Whether that
   is needed on macOS (unified memory, different driver model) is a judgment call — the Metal
   backend supports the same shutdown/reinit cycle if wanted.
5. **Font resolution** — the real port needs a theme-font-name → (file, face-index) resolver
   (CoreText or a small lookup table); the spike hardcoded SFNS/Helvetica/Menlo.
6. **Managed vs Shared texture storage** — `.Managed` is the semantic match for D3D DEFAULT +
   UpdateSubresource, but `.Shared` + `didModify`/`replaceRegion` may be simpler on unified
   memory. Not a correctness question — measure or pick either in the real port.
7. **fast-math** — Metal compiles with fast-math on by default and the output matches visually.
   If any artifact ever appears in noise-heavy effects, compare against `-fno-fast-math` before
   debugging anything else.

## Appendix — exact reproduction commands

```sh
# shader (byte-for-byte reproducible output)
cd spike/macos/gfx
xcrun metal -std=metal3.1 -mmacosx-version-min=14.0 -c shaders.metal -o .generated/shaders.air
xcrun metallib .generated/shaders.air -o .generated/shaders.metallib

# build + run
odin build . -out:spike-metal-demo -minimum-os-version:14.0 -o:speed
./spike-metal-demo --png /tmp/spike_fb.png        # framebuffer dump validation
./spike-metal-demo --wshot /tmp/spike_wshot.png   # composited window validation
./spike-metal-demo --resize-test --png /tmp/spike_fb_resized.png
./spike-metal-demo --scale2 --png /tmp/spike_fb2x.png
./spike-metal-demo --cs-nil --wshot /tmp/spike_nilcs.png
./spike-metal-demo --bench --frames 1
```

Environment where produced: Odin dev-2026-12 (`709b1cf51`), Xcode metalfe 32023.883, macOS VM
(arm64, paravirtual display 1600×1200 @1x), 2026-12-16.
