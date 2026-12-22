#ifndef VELO_UI_RESOLVE_HLSL
#define VELO_UI_RESOLVE_HLSL

#define RESOLVE_SDR 0
#define RESOLVE_PQ 1
#define RESOLVE_SCRGB 2
#define RESOLVE_LINEAR 3
#define SCRGB_REFERENCE_NITS 80.0
#define PQ_PEAK_NITS 10000.0

float3 srgb_to_linear(float3 c)
{
    float3 lo = c / 12.92;
    float3 hi = pow((c + 0.055) / 1.055, 2.4);
    return select(c <= 0.04045, lo, hi);
}

float3 linear_to_srgb(float3 c)
{
    float3 lo = c * 12.92;
    float3 hi = 1.055 * pow(max(c, 0.0), 1.0 / 2.4) - 0.055;
    return select(c <= 0.0031308, lo, hi);
}

float4 unpack_rgba(uint c)
{
    return float4(c & 0xff, (c >> 8) & 0xff, (c >> 16) & 0xff, c >> 24) / 255.0;
}

float4 premultiplied_linear(float4 srgba)
{
    return float4(srgb_to_linear(srgba.rgb) * srgba.a, srgba.a);
}

float relative_luminance(float3 c)
{
    return dot(c, float3(0.2126, 0.7152, 0.0722));
}

float3 clamp_luminance(float3 c, float lum_max)
{
    float l = relative_luminance(c);
    return l > lum_max ? c * (lum_max / l) : c;
}

float3 glass_composite(float3 background, float4 tint_srgba, float dim)
{
    return lerp(background * dim, srgb_to_linear(tint_srgba.rgb), tint_srgba.a);
}

float3 bt709_to_bt2020(float3 c)
{
    return float3(
        dot(c, float3(0.6274040, 0.3292820, 0.0433136)),
        dot(c, float3(0.0690970, 0.9195400, 0.0113612)),
        dot(c, float3(0.0163916, 0.0880132, 0.8955950)));
}

float3 pq_encode(float3 y)
{
    const float m1 = 0.1593017578125;
    const float m2 = 78.84375;
    const float c1 = 0.8359375;
    const float c2 = 18.8515625;
    const float c3 = 18.6875;
    float3 p = pow(saturate(y), m1);
    return pow((c1 + c2 * p) / (1.0 + c3 * p), m2);
}

float3 pq_decode(float3 e)
{
    const float m1 = 0.1593017578125;
    const float m2 = 78.84375;
    const float c1 = 0.8359375;
    const float c2 = 18.8515625;
    const float c3 = 18.6875;
    float3 p = pow(saturate(e), 1.0 / m2);
    return pow(max(p - c1, 0.0) / (c2 - c3 * p), 1.0 / m1);
}

float3 bt2020_to_bt709(float3 c)
{
    return float3(
        dot(c, float3(1.6604910, -0.5876411, -0.0728499)),
        dot(c, float3(-0.1245505, 1.1329000, -0.0083494)),
        dot(c, float3(-0.0181508, -0.1005789, 1.1187297)));
}

float3 decode_scene(float3 e, uint mode, float paper_white_nits)
{
    if (mode == RESOLVE_PQ)
        return bt2020_to_bt709(pq_decode(e) * (PQ_PEAK_NITS / paper_white_nits));
    if (mode == RESOLVE_SCRGB)
        return e * (SCRGB_REFERENCE_NITS / paper_white_nits);
    if (mode == RESOLVE_LINEAR)
        return e;
    return srgb_to_linear(saturate(e));
}

float3 encode_output(float3 paper, uint mode, float paper_white_nits)
{
    if (mode == RESOLVE_PQ)
        return pq_encode(bt709_to_bt2020(paper) * (paper_white_nits / PQ_PEAK_NITS));
    if (mode == RESOLVE_SCRGB)
        return paper * (paper_white_nits / SCRGB_REFERENCE_NITS);
    if (mode == RESOLVE_LINEAR)
        return paper;
    return linear_to_srgb(saturate(paper));
}

#ifdef RESOLVE_ENTRY

#define RESOLVE_RS \
    "RootConstants(num32BitConstants=8, b0)," \
    "DescriptorTable(SRV(t0, numDescriptors=2))," \
    "DescriptorTable(UAV(u0))"

cbuffer ResolveConstants : register(b0)
{
    uint resolve_mode;
    float resolve_paper_white;
    uint2 resolve_origin;
    uint2 resolve_size;
    uint2 resolve_pad;
};

Texture2D<float4> resolve_ui_tile : register(t0);
Texture2D<float4> resolve_scene : register(t1);
RWTexture2D<float4> resolve_output : register(u0);

[RootSignature(RESOLVE_RS)]
[numthreads(8, 8, 1)]
void cs_resolve(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= resolve_size))
        return;
    uint2 p = resolve_origin + id.xy;
    float4 ui = resolve_ui_tile[id.xy];
    float3 scene = decode_scene(resolve_scene[p].rgb, resolve_mode, resolve_paper_white);
    float3 c = ui.rgb + scene * (1.0 - ui.a);
    resolve_output[p] = float4(encode_output(c, resolve_mode, resolve_paper_white), 1.0);
}

#endif

#endif
