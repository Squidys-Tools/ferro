// Metal (MSL) port of ferro's ui/shaders.hlsl. Kept line-for-line parallel where possible so the
// real port can diff the two. Every UI element is one instanced quad. `params.z` picks the mode:
//   0 rounded rectangle (optional border, optional feather)
//   1 glyph from the font atlas (R8 coverage)
//   2 paper grain   3 brush stroke   4 enso   5 mountains
//   6 icon atlas image (params.w = colour saturation, 0 = greyscale)
//   7 theme background image (cover-fit uv computed on the CPU)
//   8 vertical gradient color -> bcolor
//   9 thumbnail atlas   10 skin atlas (point sampling)

#include <metal_stdlib>
using namespace metal;

struct Globals {
    float2 screen;
    float2 _pad;
};

// Matches the Odin `Quad` struct / D3D11 input layout: six float4 slots, 96 bytes per instance.
struct QuadIn {
    float4 rect   [[attribute(0)]]; // x, y, w, h in pixels
    float4 uv     [[attribute(1)]]; // glyph: u0, v0, u1, v1; procedural: seed, extra
    float4 color  [[attribute(2)]];
    float4 bcolor [[attribute(3)]];
    float4 params [[attribute(4)]]; // radius, border width, mode, feather / strength
    float4 clip   [[attribute(5)]]; // x0, y0, x1, y1: pixels outside are discarded
};

struct VSOut {
    float4 pos      [[position]];
    float2 local;
    float2 uv;
    // HLSL marks these `nointerpolation`. They are constant across all four vertices of a quad
    // anyway (every corner copies the same instance field), but [[flat]] makes it exact.
    float4 seed     [[flat]];
    float4 color    [[flat]];
    float4 bcolor   [[flat]];
    float4 params   [[flat]];
    float2 size     [[flat]];
    float4 clip     [[flat]];
};

vertex VSOut vs_main(QuadIn q [[stage_in]], constant Globals &g [[buffer(0)]], uint vid [[vertex_id]]) {
    float2 corner = float2(vid & 1, vid >> 1);
    float2 p = q.rect.xy + corner * q.rect.zw;
    VSOut o;
    // Same pixel -> clip-space mapping as D3D: x right 0..w -> -1..1, y down 0..h -> 1..-1.
    // Metal's viewport is y-down and z is 0..1, identical to D3D11.
    o.pos = float4(p / g.screen * float2(2, -2) + float2(-1, 1), 0, 1);
    o.local = (corner - 0.5) * q.rect.zw;
    o.uv = mix(q.uv.xy, q.uv.zw, corner);   // HLSL lerp -> MSL mix
    o.seed = q.uv;
    o.color = q.color;
    o.bcolor = q.bcolor;
    o.params = q.params;
    o.size = q.rect.zw;
    o.clip = q.clip;
    return o;
}

float hash21(float2 p) {
    p = fract(p * float2(123.34, 456.21));  // HLSL frac -> MSL fract
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}

float vnoise(float2 p) {
    float2 i = floor(p);
    float2 f = fract(p);
    float2 u = f * f * (3 - 2 * f);
    return mix(mix(hash21(i), hash21(i + float2(1, 0)), u.x),
               mix(hash21(i + float2(0, 1)), hash21(i + float2(1, 1)), u.x), u.y);
}

float fbm(float2 p) {
    float v = 0, a = 0.5;
    for (int k = 0; k < 5; k++) {           // HLSL [unroll] dropped: MSL has no unroll pragma, the compiler unrolls small loops itself
        v += a * vnoise(p);
        p = p * 2.03 + 17.1;
        a *= 0.5;
    }
    return v;
}

float rounded_box(float2 p, float2 half_size, float r) {
    float2 q = abs(p) - half_size + r;
    return length(max(q, 0.0f)) + min(max(q.x, q.y), 0.0f) - r;
}

float4 shape(VSOut i) {
    float r = min(i.params.x, min(i.size.x, i.size.y) * 0.5);
    float feather = max(i.params.w, 0.5);
    float d = rounded_box(i.local, i.size * 0.5 - i.params.w, r);
    float outer = saturate(0.5 - d / (feather * 2));
    float4 c = i.color;
    if (i.params.y > 0) {
        c = mix(i.bcolor, i.color, saturate(0.5 - (d + i.params.y)));
    }
    return float4(c.rgb, c.a * outer);
}

float4 paper(VSOut i) {
    float2 px = i.pos.xy;
    float fine = vnoise(px * 0.9) - 0.5;
    float2 r1 = float2(px.x * 0.8 + px.y * 0.6, px.y * 0.8 - px.x * 0.6);
    float2 r2 = float2(px.x * 0.6 - px.y * 0.8, px.y * 0.6 + px.x * 0.8);
    float fibre = max(vnoise(r1 * float2(0.04, 0.7)), vnoise(r2 * float2(0.04, 0.7) + 31.7));
    fibre = smoothstep(0.8, 0.98, fibre) * smoothstep(0.45, 0.7, fbm(px * 0.02 + 5.3));
    float cloud = fbm(px * 0.003) - 0.5;
    float k = i.params.w;
    float3 c = i.color.rgb * (1 + k * (0.03 * fine - 0.03 * fibre + 0.05 * cloud));
    return float4(c, i.color.a);
}

float4 brush(VSOut i) {
    float s = i.seed.x;
    float u = i.local.x / i.size.x + 0.5;
    float v = i.local.y / (i.size.y * 0.5);
    float head = sqrt(saturate(u / 0.05));
    float tail = 1 - pow(smoothstep(0.45, 1.0, u), 1.6);
    float press = head * (0.35 + 0.65 * tail);
    float wobble = (vnoise(float2(u * 9 + s * 7.3, s)) - 0.5) * 0.14;
    float bow = sin(u * 3.14159) * 0.12 * (hash21(float2(s, 2.1)) - 0.5);
    float ragged = (vnoise(float2(u * 28 + s, v * 2 + s)) - 0.5) * 0.07;
    float edge = press * (0.94 + wobble) - abs(v - bow) - ragged;
    float alpha = saturate(edge * i.size.y * 0.5 + 0.5) * saturate(tail * 6);
    float dry = smoothstep(0.55, 1.0, u);
    float bristle = vnoise(float2(u * 1.8 + s * 3.1, v * 9 + s));
    alpha *= 1 - dry * smoothstep(0.42, 0.62, bristle);
    float density = 0.88 + 0.12 * fbm(float2(u * 4 + s, v * 1.5));
    return float4(i.color.rgb, i.color.a * alpha * density);
}

float4 enso(VSOut i) {
    float s = i.seed.x;
    float2 p = i.local / (i.size.x * 0.5);
    float r = length(p);
    float a = atan2(p.y, p.x);
    float q = fract((a + 2.3) / 6.28318 + 1);
    float radius = 0.76 + 0.03 * sin(a * 2 + s) + 0.02 * (vnoise(float2(q * 6, s)) - 0.5);
    float thick = 0.15 * (1.05 - 0.6 * q) * (0.85 + 0.3 * vnoise(float2(q * 9 + s, 1.7)));
    float dist = abs(r - radius);
    float alpha = saturate((thick - dist) * i.size.x * 0.5);
    float n = vnoise(float2(q * 3 + s, (r - radius) / thick * 5));
    alpha *= 1 - smoothstep(0.5, 0.95, q) * smoothstep(0.3, 0.7, n);
    alpha *= 1 - smoothstep(0.86, 0.92, q + (n - 0.5) * 0.06);
    return float4(i.color.rgb, i.color.a * alpha * (0.88 + 0.12 * n));
}

float4 mountains(VSOut i) {
    float s = i.seed.x;
    float freq = i.seed.y;
    float x = i.local.x / i.size.x + 0.5;
    float y = i.local.y / i.size.y + 0.5;
    float h = fbm(float2(x * freq + s, s * 0.37));
    float ridge = max(0.85 - 1.25 * (h - 0.3), 0.12);
    float above = (y - ridge) * i.size.y;
    float alpha = saturate(above * 0.7);
    alpha *= 1 - smoothstep(0, 0.4, y - ridge);
    alpha *= 1 - smoothstep(0.8, 1.0, y);
    alpha *= 0.7 + 0.6 * fbm(i.pos.xy * 0.012 + s);
    return float4(i.color.rgb, i.color.a * alpha);
}

float4 photo(VSOut i, texture2d<float> images, sampler samp) {
    float4 c = images.sample(samp, i.uv);
    float r = min(i.params.x, min(i.size.x, i.size.y) * 0.5);
    float mask = saturate(0.5 - rounded_box(i.local, i.size * 0.5, r));
    return float4(c.rgb, c.a * mask * i.color.a);
}

float4 image(VSOut i, texture2d<float> icons, sampler samp) {
    float4 c = icons.sample(samp, i.uv);
    float r = min(i.params.x, min(i.size.x, i.size.y) * 0.5);
    float mask = saturate(0.5 - rounded_box(i.local, i.size * 0.5, r));
    float grey = dot(c.rgb, float3(0.299, 0.587, 0.114));
    return float4(mix(float3(grey), c.rgb, i.params.w), c.a * mask * i.color.a);  // grey.xxx -> float3(grey)
}

float4 thumb(VSOut i, texture2d<float> thumbs, sampler samp) {
    float4 c = thumbs.sample(samp, i.uv);
    float r = min(i.params.x, min(i.size.x, i.size.y) * 0.5);
    float mask = saturate(0.5 - rounded_box(i.local, i.size * 0.5, r));
    return float4(c.rgb, c.a * mask * i.color.a);
}

float4 skin(VSOut i, texture2d<float> skins, sampler point_samp) {
    float4 c = skins.sample(point_samp, i.uv);
    return float4(c.rgb, c.a * i.color.a);
}

float4 gradient(VSOut i) {
    float r = min(i.params.x, min(i.size.x, i.size.y) * 0.5);
    float mask = saturate(0.5 - rounded_box(i.local, i.size * 0.5, r));
    float4 c = mix(i.color, i.bcolor, saturate(i.local.y / i.size.y + 0.5));
    return float4(c.rgb, c.a * mask);
}

fragment float4 ps_main(VSOut i [[stage_in]],
                        texture2d<float> atlas  [[texture(0)]],
                        texture2d<float> icons  [[texture(1)]],
                        texture2d<float> images [[texture(2)]],
                        texture2d<float> thumbs [[texture(3)]],
                        texture2d<float> skins  [[texture(4)]],
                        sampler samp            [[sampler(0)]],
                        sampler point_samp      [[sampler(1)]]) {
    // HLSL clip(float4): discards when ANY component < 0; a zero component keeps the pixel.
    float4 ctest = float4(i.pos.xy - i.clip.xy, i.clip.zw - i.pos.xy);
    if (any(ctest < 0.0f)) {
        discard_fragment();
    }
    int mode = int(round(i.params.z));
    switch (mode) {
    case 1:  return float4(i.color.rgb, i.color.a * atlas.sample(samp, i.uv).r);
    case 2:  return paper(i);
    case 3:  return brush(i);
    case 4:  return enso(i);
    case 5:  return mountains(i);
    case 6:  return image(i, icons, samp);
    case 7:  return photo(i, images, samp);
    case 8:  return gradient(i);
    case 9:  return thumb(i, thumbs, samp);
    case 10: return skin(i, skins, point_samp);
    default: return shape(i);
    }
}
