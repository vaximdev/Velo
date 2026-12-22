#include "resolve.hlsl"

#define UI_RS \
    "RootFlags(0)," \
    "RootConstants(num32BitConstants=16, b0)," \
    "SRV(t0)," \
    "SRV(t3)," \
    "DescriptorTable(SRV(t1, numDescriptors=2))," \
    "StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP, addressW=TEXTURE_ADDRESS_CLAMP)"

#define KIND_SOLID 0
#define KIND_GRADIENT 1
#define KIND_BORDER 2
#define KIND_GLASS 3
#define KIND_GLYPH 4
#define KIND_SEGMENT 5

struct Quad
{
    float4 rect;
    uint2 radii;
    uint2 uv;
    uint3 color;
    float stroke;
    float param;
    uint ksso;
    uint clip;
    float aux;
};

cbuffer UiConstants : register(b0)
{
    float2 viewport;
    float2 glass_texel;
    float lum_max;
    float text_gamma;
    float blur_offset;
    float output_scale;
    float sheen_band;
    float rim_band;
    float rim_gain;
    float rim_min;
    float rim_max;
    uint instance_base;
    uint quad_count;
    uint clip_count;
};

StructuredBuffer<Quad> quads : register(t0);
StructuredBuffer<float4> clips : register(t3);
Texture2D<float> glyph_atlas : register(t1);
Texture2D<float4> glass_blur : register(t2);
SamplerState linear_clamp : register(s0);

struct VSOut
{
    float4 pos : SV_Position;
    nointerpolation uint id : QUAD_ID;
};

float4 raster_bounds(Quad q)
{
    uint kind = q.ksso & 0xff;
    float4 r = q.rect;
    float4 b;
    if (kind == KIND_SEGMENT)
    {
        float pad = q.stroke * 0.5 + 2.0;
        b = float4(min(r.x, r.z) - pad, min(r.y, r.w) - pad, max(r.x, r.z) + pad, max(r.y, r.w) + pad);
    }
    else if (kind == KIND_GLYPH)
    {
        b = r;
    }
    else if (kind == KIND_BORDER)
    {
        float pad = 2.0 + max(q.param, 0.0);
        b = r + float4(-pad, -pad, pad, pad);
    }
    else
    {
        b = r + float4(-1.0, -1.0, 1.0, 1.0);
    }
    return float4(floor(b.xy), ceil(b.zw));
}

[RootSignature(UI_RS)]
VSOut vs_quad(uint vid : SV_VertexID, uint iid : SV_InstanceID)
{
    uint index = instance_base + iid;
    VSOut o;
    o.id = index;
    if (index >= quad_count)
    {
        o.pos = float4(-2.0, -2.0, 0.0, 1.0);
        return o;
    }
    Quad q = quads[index];
    float4 b = raster_bounds(q);
    float2 corner = float2(vid & 1, vid >> 1);
    float2 p = lerp(b.xy, b.zw, corner);
    o.pos = float4(p.x / viewport.x * 2.0 - 1.0, 1.0 - p.y / viewport.y * 2.0, 0.0, 1.0);
    return o;
}

float4 corner_radii(uint2 radii)
{
    return float4(radii.x & 0xffff, radii.x >> 16, radii.y & 0xffff, radii.y >> 16) * 0.25;
}

float sd_round_rect(float2 p, float4 r, uint2 radii)
{
    float2 c = (r.xy + r.zw) * 0.5;
    float2 he = (r.zw - r.xy) * 0.5;
    float4 rad = corner_radii(radii);
    float2 d = p - c;
    float rr = d.x > 0.0 ? (d.y > 0.0 ? rad.z : rad.y) : (d.y > 0.0 ? rad.w : rad.x);
    rr = min(rr, min(he.x, he.y));
    float2 q = abs(d) - he + rr;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - rr;
}

float sd_octagon(float2 p, float r)
{
    const float3 k = float3(-0.9238795325, 0.3826834323, 0.4142135623);
    p = abs(p);
    p -= 2.0 * min(dot(k.xy, p), 0.0) * k.xy;
    p -= 2.0 * min(dot(float2(-k.x, k.y), p), 0.0) * float2(-k.x, k.y);
    p -= float2(clamp(p.x, -k.z * r, k.z * r), r);
    return length(p) * sign(p.y);
}

float sd_triangle(float2 p, float2 p0, float2 p1, float2 p2)
{
    float2 e0 = p1 - p0;
    float2 e1 = p2 - p1;
    float2 e2 = p0 - p2;
    float2 v0 = p - p0;
    float2 v1 = p - p1;
    float2 v2 = p - p2;
    float2 pq0 = v0 - e0 * clamp(dot(v0, e0) / dot(e0, e0), 0.0, 1.0);
    float2 pq1 = v1 - e1 * clamp(dot(v1, e1) / dot(e1, e1), 0.0, 1.0);
    float2 pq2 = v2 - e2 * clamp(dot(v2, e2) / dot(e2, e2), 0.0, 1.0);
    float s = sign(e0.x * e2.y - e0.y * e2.x);
    float2 d0 = float2(dot(pq0, pq0), s * (v0.x * e0.y - v0.y * e0.x));
    float2 d1 = float2(dot(pq1, pq1), s * (v1.x * e1.y - v1.y * e1.x));
    float2 d2 = float2(dot(pq2, pq2), s * (v2.x * e2.y - v2.y * e2.x));
    float2 d = min(min(d0, d1), d2);
    return -sqrt(d.x) * sign(d.y);
}

float sd_segment(float2 p, float2 a, float2 b, float half_width)
{
    float2 pa = p - a;
    float2 ba = b - a;
    float h = saturate(dot(pa, ba) / max(dot(ba, ba), 1e-6));
    return length(pa - ba * h) - half_width;
}

float shape_sdf(Quad q, float2 p)
{
    uint shape = (q.ksso >> 8) & 0xff;
    float4 r = q.rect;
    float2 c = (r.xy + r.zw) * 0.5;
    float2 he = (r.zw - r.xy) * 0.5;
    if (shape == 1)
        return sd_octagon(p - c, min(he.x, he.y));
    if (shape == 2)
        return sd_triangle(p, r.xy, float2(r.z, c.y), float2(r.x, r.w));
    if (shape == 3)
        return sd_triangle(p, float2(r.z, r.y), float2(r.z, r.w), float2(r.x, c.y));
    if (shape == 4)
        return sd_triangle(p, float2(r.x, r.w), float2(c.x, r.y), r.zw);
    if (shape == 5)
        return sd_triangle(p, r.xy, float2(c.x, r.w), float2(r.z, r.y));
    return sd_round_rect(p, r, q.radii);
}

float primary_distance(Quad q, float2 p, uint kind)
{
    if (kind == KIND_GLYPH)
        return 0.0;
    if (kind == KIND_SEGMENT)
        return sd_segment(p, q.rect.xy, q.rect.zw, q.stroke * 0.5);
    return shape_sdf(q, p);
}

float4 gradient_srgba(Quad q, float2 p)
{
    float angle = radians(q.param);
    float2 dir = float2(sin(angle), -cos(angle));
    float2 size = q.rect.zw - q.rect.xy;
    float len = abs(size.x * dir.x) + abs(size.y * dir.y);
    float t = saturate(dot(p - (q.rect.xy + q.rect.zw) * 0.5, dir) / max(len, 1e-3) + 0.5);
    float4 c0 = unpack_rgba(q.color.x);
    float4 c1 = unpack_rgba(q.color.y);
    float4 c2 = unpack_rgba(q.color.z);
    return t < 0.5 ? lerp(c0, c1, t * 2.0) : lerp(c1, c2, t * 2.0 - 1.0);
}

float3 glass_background(float2 p)
{
    float2 uv = p / viewport;
    float2 h = glass_texel * 0.5 * blur_offset;
    float3 s = glass_blur.SampleLevel(linear_clamp, uv + float2(-2.0 * h.x, 0.0), 0).rgb;
    s += glass_blur.SampleLevel(linear_clamp, uv + float2(-h.x, h.y), 0).rgb * 2.0;
    s += glass_blur.SampleLevel(linear_clamp, uv + float2(0.0, 2.0 * h.y), 0).rgb;
    s += glass_blur.SampleLevel(linear_clamp, uv + float2(h.x, h.y), 0).rgb * 2.0;
    s += glass_blur.SampleLevel(linear_clamp, uv + float2(2.0 * h.x, 0.0), 0).rgb;
    s += glass_blur.SampleLevel(linear_clamp, uv + float2(h.x, -h.y), 0).rgb * 2.0;
    s += glass_blur.SampleLevel(linear_clamp, uv + float2(0.0, -2.0 * h.y), 0).rgb;
    s += glass_blur.SampleLevel(linear_clamp, uv + float2(-h.x, -h.y), 0).rgb * 2.0;
    return s / 12.0;
}

float4 ps_ui(VSOut i) : SV_Target
{
    if (i.id >= quad_count)
        return float4(0.0, 0.0, 0.0, 0.0);
    Quad q = quads[i.id];
    if (q.clip >= clip_count)
        return float4(0.0, 0.0, 0.0, 0.0);
    float2 p = i.pos.xy;
    uint kind = q.ksso & 0xff;
    float d = primary_distance(q, p, kind);
    float w = max(abs(ddx_fine(d)) + abs(ddy_fine(d)), 1e-3);
    float cov = saturate(0.5 - d / w);
    float4 cr = clips[q.clip];
    float inside = all(and(p >= cr.xy, p < cr.zw)) ? 1.0 : 0.0;
    float opacity = float(q.ksso >> 24) / 255.0 * inside;
    float4 c0 = unpack_rgba(q.color.x);
    float4 c1 = unpack_rgba(q.color.y);
    float4 o = float4(0.0, 0.0, 0.0, 0.0);
    if (kind == KIND_SOLID || kind == KIND_SEGMENT)
    {
        o = premultiplied_linear(c0) * cov;
    }
    else if (kind == KIND_GRADIENT)
    {
        o = premultiplied_linear(gradient_srgba(q, p)) * cov;
    }
    else if (kind == KIND_BORDER)
    {
        float ring = saturate(cov - saturate(0.5 - (d + q.stroke) / w));
        float4 ring_c = premultiplied_linear(c0) * ring;
        float g = q.param > 0.0 && d > 0.0 ? saturate(1.0 - d / q.param) : 0.0;
        float4 glow_c = premultiplied_linear(c1) * (g * g);
        o = ring_c + glow_c * (1.0 - ring_c.a);
    }
    else if (kind == KIND_GLASS)
    {
        float height = max(q.rect.w - q.rect.y, 1.0);
        float yl = (p.y - q.rect.y) / height;
        float sheen = float((q.ksso >> 16) & 0xff) / 255.0;
        float wash = saturate(1.0 - yl / sheen_band);
        float3 col = glass_composite(glass_background(p), c0, q.param);
        col = lerp(col, float3(1.0, 1.0, 1.0), sheen * 0.5 * wash * wash);
        col = clamp_luminance(col, lum_max);
        float rim = saturate(cov - saturate(0.5 - (d + q.stroke) / w));
        float top = saturate(1.0 - yl / rim_band);
        float rim_a = clamp(c1.a + sheen * top * rim_gain, rim_min, rim_max);
        col = lerp(col, srgb_to_linear(c1.rgb), rim * rim_a);
        o = float4(col * cov, cov);
    }
    else if (kind == KIND_GLYPH)
    {
        int2 texel = int2(q.uv.x & 0xffff, q.uv.x >> 16) + int2(floor(p - q.rect.xy));
        float a = pow(glyph_atlas.Load(int3(texel, 0)), text_gamma) * c0.a;
        o = float4(srgb_to_linear(c0.rgb) * a, a);
    }
    o *= opacity;
    return float4(o.rgb * output_scale, o.a);
}
