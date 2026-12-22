#define GLASS_RS \
    "RootConstants(num32BitConstants=40, b0)," \
    "DescriptorTable(SRV(t0))," \
    "DescriptorTable(UAV(u0))," \
    "StaticSampler(s0, filter=FILTER_MIN_MAG_MIP_LINEAR, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP, addressW=TEXTURE_ADDRESS_CLAMP)"

#define MAX_GLASS 8

cbuffer GlassConstants : register(b0)
{
    float2 src_texel;
    float2 dst_texel;
    float offset;
    float src_scale;
    uint roi_count;
    uint glass_pad;
    int4 rois[MAX_GLASS];
};

Texture2D<float4> src : register(t0);
RWTexture2D<float4> dst : register(u0);
SamplerState linear_clamp : register(s0);

float3 tap(float2 uv)
{
    return src.SampleLevel(linear_clamp, uv, 0).rgb * src_scale;
}

bool roi_pixel(uint3 g, uint3 t, out int2 px)
{
    px = int2(0, 0);
    if (g.z >= roi_count || g.z >= MAX_GLASS)
        return false;
    int4 r = rois[g.z];
    px = r.xy + int2(g.xy * 8 + t.xy);
    return all(px < r.zw);
}

[RootSignature(GLASS_RS)]
[numthreads(8, 8, 1)]
void cs_down(uint3 g : SV_GroupID, uint3 t : SV_GroupThreadID)
{
    int2 px;
    if (!roi_pixel(g, t, px))
        return;
    float2 uv = (float2(px) + 0.5) * dst_texel;
    float2 h = src_texel * 0.5 * offset;
    float3 s = tap(uv) * 4.0;
    s += tap(uv - h);
    s += tap(uv + h);
    s += tap(uv + float2(h.x, -h.y));
    s += tap(uv - float2(h.x, -h.y));
    dst[px] = float4(s * 0.125, 1.0);
}

[RootSignature(GLASS_RS)]
[numthreads(8, 8, 1)]
void cs_up(uint3 g : SV_GroupID, uint3 t : SV_GroupThreadID)
{
    int2 px;
    if (!roi_pixel(g, t, px))
        return;
    float2 uv = (float2(px) + 0.5) * dst_texel;
    float2 h = src_texel * 0.5 * offset;
    float3 s = tap(uv + float2(-2.0 * h.x, 0.0));
    s += tap(uv + float2(-h.x, h.y)) * 2.0;
    s += tap(uv + float2(0.0, 2.0 * h.y));
    s += tap(uv + float2(h.x, h.y)) * 2.0;
    s += tap(uv + float2(2.0 * h.x, 0.0));
    s += tap(uv + float2(h.x, -h.y)) * 2.0;
    s += tap(uv + float2(0.0, -2.0 * h.y));
    s += tap(uv + float2(-h.x, -h.y)) * 2.0;
    dst[px] = float4(s / 12.0, 1.0);
}
