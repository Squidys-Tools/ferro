// Every UI element is one instanced quad. `params.z` picks what the quad draws:
//   0 rounded rectangle (optional border, optional feather for soft ink-wash shapes)
//   1 glyph from the font atlas
//   2 paper: flat colour with procedural washi grain and fibres
//   3 brush stroke: tapered horizontal ink stroke with ragged edges and a dry-brush tail
//   4 enso: hand-drawn zen circle
//   5 mountains: ink-wash ridge line fading into mist
//   7 theme background image (cover-fit uv computed on the CPU), rounded corners
//   6 image from the icon atlas, with rounded corners; params.w is the colour saturation (0 = greyscale)
//   8 vertical gradient from color (top) to bcolor (bottom), rounded corners
//   9 screenshot/world thumbnail from the thumbnail atlas, rounded corners
//  10 nearest-neighbour skin preview from the skin atlas
// Procedural modes take a seed in uv.x so every stroke looks different but stays stable between frames.

cbuffer Globals : register(b0) {
    float2 screen;
    float2 _pad;
};

struct Quad {
    float4 rect   : RECT;   // x, y, w, h in pixels
    float4 uv     : UV;     // glyph: u0, v0, u1, v1; procedural: seed, extra
    float4 color  : COLOR;
    float4 bcolor : BCOLOR;
    float4 params : PARAMS; // radius, border width, mode, feather / strength
    float4 clip   : CLIP;   // x0, y0, x1, y1: pixels outside are discarded (scroll areas)
};

struct VSOut {
    float4 pos                    : SV_Position;
    float2 local                  : LOCAL;
    float2 uv                     : TEXCOORD;
    nointerpolation float4 seed   : SEED;
    nointerpolation float4 color  : COLOR;
    nointerpolation float4 bcolor : BCOLOR;
    nointerpolation float4 params : PARAMS;
    nointerpolation float2 size   : SIZE;
    nointerpolation float4 clip   : CLIP;
};

VSOut vs_main(Quad q, uint vid : SV_VertexID) {
    float2 corner = float2(vid & 1, vid >> 1);
    float2 p = q.rect.xy + corner * q.rect.zw;
    VSOut o;
    o.pos = float4(p / screen * float2(2, -2) + float2(-1, 1), 0, 1);
    o.local = (corner - 0.5) * q.rect.zw;
    o.uv = lerp(q.uv.xy, q.uv.zw, corner);
    o.seed = q.uv;
    o.color = q.color;
    o.bcolor = q.bcolor;
    o.params = q.params;
    o.size = q.rect.zw;
    o.clip = q.clip;
    return o;
}

Texture2D atlas : register(t0);
Texture2D icons : register(t1);
Texture2D images : register(t2);
Texture2D thumbs : register(t3);
Texture2D skins : register(t4);
SamplerState samp : register(s0);
SamplerState point_samp : register(s1);

float hash21(float2 p) {
    p = frac(p * float2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return frac(p.x * p.y);
}

float vnoise(float2 p) {
    float2 i = floor(p);
    float2 f = frac(p);
    float2 u = f * f * (3 - 2 * f);
    return lerp(lerp(hash21(i), hash21(i + float2(1, 0)), u.x),
                lerp(hash21(i + float2(0, 1)), hash21(i + float2(1, 1)), u.x), u.y);
}

float fbm(float2 p) {
    float v = 0, a = 0.5;
    [unroll] for (int k = 0; k < 5; k++) {
        v += a * vnoise(p);
        p = p * 2.03 + 17.1;
        a *= 0.5;
    }
    return v;
}

float rounded_box(float2 p, float2 half_size, float r) {
    float2 q = abs(p) - half_size + r;
    return length(max(q, 0)) + min(max(q.x, q.y), 0) - r;
}

float4 shape(VSOut i) {
    float r = min(i.params.x, min(i.size.x, i.size.y) * 0.5);
    float feather = max(i.params.w, 0.5);
    float d = rounded_box(i.local, i.size * 0.5 - i.params.w, r);
    float outer = saturate(0.5 - d / (feather * 2));
    float4 c = i.color;
    if (i.params.y > 0) {
        c = lerp(i.bcolor, i.color, saturate(0.5 - (d + i.params.y)));
    }
    return float4(c.rgb, c.a * outer);
}

float4 paper(VSOut i) {
    float2 px = i.pos.xy;
    float fine = vnoise(px * 0.9) - 0.5;
    // Short fibres at two crossing angles, so the grain has no dominant direction.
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
    float u = i.local.x / i.size.x + 0.5;      // 0 at the start of the stroke, 1 at the tail
    float v = i.local.y / (i.size.y * 0.5);    // -1 .. 1 across the stroke
    // Pressure: a rounded press at the start, lifting off into a pointed tail.
    float head = sqrt(saturate(u / 0.05));
    float tail = 1 - pow(smoothstep(0.45, 1.0, u), 1.6);
    float press = head * (0.35 + 0.65 * tail);
    float wobble = (vnoise(float2(u * 9 + s * 7.3, s)) - 0.5) * 0.14;
    float bow = sin(u * 3.14159) * 0.12 * (hash21(float2(s, 2.1)) - 0.5);
    float ragged = (vnoise(float2(u * 28 + s, v * 2 + s)) - 0.5) * 0.07;
    float edge = press * (0.94 + wobble) - abs(v - bow) - ragged;
    float alpha = saturate(edge * i.size.y * 0.5 + 0.5) * saturate(tail * 6);
    // Dry brush: bristles run out of ink towards the tail, leaving thin streaks along the stroke.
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
    // Progress along the stroke, drawn clockwise from the lower left; the last part stays open.
    float a = atan2(p.y, p.x);
    float q = frac((a + 2.3) / 6.28318 + 1);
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
    float y = i.local.y / i.size.y + 0.5;      // 0 top .. 1 bottom
    // Contrast-stretched noise gives tall, misty peaks rather than rolling hills.
    float h = fbm(float2(x * freq + s, s * 0.37));
    // Only the peaks are capped; valleys may drop below the quad and open into mist.
    float ridge = max(0.85 - 1.25 * (h - 0.3), 0.12);
    float above = (y - ridge) * i.size.y;       // pixels below the ridge line
    float alpha = saturate(above * 0.7);
    // Dark ridges that dissolve downward into mist, gone before the bottom of the quad.
    alpha *= 1 - smoothstep(0, 0.4, y - ridge);
    alpha *= 1 - smoothstep(0.8, 1.0, y);
    alpha *= 0.7 + 0.6 * fbm(i.pos.xy * 0.012 + s);
    return float4(i.color.rgb, i.color.a * alpha);
}

float4 photo(VSOut i) {
    float4 c = images.Sample(samp, i.uv);
    float r = min(i.params.x, min(i.size.x, i.size.y) * 0.5);
    float mask = saturate(0.5 - rounded_box(i.local, i.size * 0.5, r));
    return float4(c.rgb, c.a * mask * i.color.a);
}

float4 image(VSOut i) {
    float4 c = icons.Sample(samp, i.uv);
    float r = min(i.params.x, min(i.size.x, i.size.y) * 0.5);
    float mask = saturate(0.5 - rounded_box(i.local, i.size * 0.5, r));
    float grey = dot(c.rgb, float3(0.299, 0.587, 0.114));
    return float4(lerp(grey.xxx, c.rgb, i.params.w), c.a * mask * i.color.a);
}

float4 thumb(VSOut i) {
    float4 c = thumbs.Sample(samp, i.uv);
    float r = min(i.params.x, min(i.size.x, i.size.y) * 0.5);
    float mask = saturate(0.5 - rounded_box(i.local, i.size * 0.5, r));
    return float4(c.rgb, c.a * mask * i.color.a);
}

float4 skin(VSOut i) {
    float4 c = skins.Sample(point_samp, i.uv);
    return float4(c.rgb, c.a * i.color.a);
}

float4 gradient(VSOut i) {
    float r = min(i.params.x, min(i.size.x, i.size.y) * 0.5);
    float mask = saturate(0.5 - rounded_box(i.local, i.size * 0.5, r));
    float4 c = lerp(i.color, i.bcolor, saturate(i.local.y / i.size.y + 0.5));
    return float4(c.rgb, c.a * mask);
}

float4 ps_main(VSOut i) : SV_Target {
    clip(float4(i.pos.xy - i.clip.xy, i.clip.zw - i.pos.xy));
    int mode = (int)round(i.params.z);
    switch (mode) {
    case 1:  return float4(i.color.rgb, i.color.a * atlas.Sample(samp, i.uv).r);
    case 2:  return paper(i);
    case 3:  return brush(i);
    case 4:  return enso(i);
    case 5:  return mountains(i);
    case 6:  return image(i);
    case 7:  return photo(i);
    case 8:  return gradient(i);
    case 9:  return thumb(i);
    case 10: return skin(i);
    default: return shape(i);
    }
}
