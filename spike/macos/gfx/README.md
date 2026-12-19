# ferro Metal spike — instanced-quad renderer on macOS

Throwaway phase-0 spike: can ferro's D3D11 instanced-quad UI renderer (`ui/gfx.odin` +
`ui/shaders.hlsl`) be ported to Metal on macOS arm64, with the same visual output?
**Answer: yes.** Findings and every decision are documented in
[spike/reports/phase0-metal.md](../../reports/phase0-metal.md) — read that first.

Nothing here is production code. `gfx_metal.odin` is structured so it can be diffed
line-by-line against `ui/gfx.odin` when doing the real port; `window.odin` is deliberately
crude scaffolding (the window/input spike owns real windowing findings).

## Build

```sh
# 1. compile the shader offline (only needed when shaders.metal changes)
xcrun metal -std=metal3.1 -mmacosx-version-min=14.0 -c shaders.metal -o .generated/shaders.air
xcrun metallib .generated/shaders.air -o .generated/shaders.metallib

# 2. build the demo (embeds .generated/shaders.metallib via #load)
odin build . -out:spike-metal-demo -minimum-os-version:14.0 -o:speed
```

Requires Xcode (for the metal toolchain) and Odin dev-2026-12 (`brew install odin`).

## Run

```sh
./spike-metal-demo                        # interactive window, render-on-demand
./spike-metal-demo --bench                # 10k-quad x 60-frame benchmark, then the demo
./spike-metal-demo --frames 5             # render 5 frames and exit (headless-ish)
./spike-metal-demo --png /tmp/fb.png      # dump the first frame's pixels as RGBA PNG and exit
./spike-metal-demo --wshot /tmp/win.png   # capture the composited window after 2 frames and exit
./spike-metal-demo --resize-test --png /tmp/r.png   # resize window mid-run, dump the resized frame
./spike-metal-demo --scale2               # experiment: force the whole pipeline to backing scale 2
./spike-metal-demo --cs-nil               # experiment: don't set CAMetalLayer.colorspace
```

`--png` uses a blit-encoder copy of the drawable (exactly what the GPU produced).
`--wshot` uses `CGWindowListCreateImage` on our own window, which needs no screen-recording
permission and validates what actually lands on screen (compositor included).

## Files

| file | what it is |
|---|---|
| `shaders.metal` | MSL port of `ui/shaders.hlsl`, all 11 quad modes, with per-construct HLSL→MSL notes |
| `gfx_metal.odin` | the Metal backend mirroring `ui/gfx.odin`: device/queue/layer, pipeline, samplers, 5 texture slots, per-frame instance buffer, `gfx_frame` |
| `font.odin` | stb_truetype atlas packing copied from `ui/font.odin`; macOS font files + TTC face indices |
| `window.odin` | minimal NSWindow + CAMetalLayer host, render-on-demand event loop |
| `main.odin` | ferro-like demo scene (dark theme, every shader mode, clipping, icons, alpha fade) + CLI flags + 10k benchmark |
| `png_dump.odin` | drawable readback + minimal PNG encoder (core:image/png is decode-only) |
| `wshot.odin` | own-window composited capture |
| `assets/hugeicons.ttf` | ferro's icon font subset, copied from `ui/assets/` |

## Caveats

- This machine is a macOS **VM** with a paravirtual 1x display (`AppleParavirtDisplay`).
  Retina/2x validation on real hardware is still open — see the report.
- The demo substitutes SFNS/Helvetica/Menlo for ferro's themed Windows fonts; the packing
  pipeline itself is unchanged.
- Window chrome, DPI-change edge cases and input are out of scope here.
