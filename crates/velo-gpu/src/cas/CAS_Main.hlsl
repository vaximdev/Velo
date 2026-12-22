// AMD FidelityFX Contrast Adaptive Sharpening (CAS), sharpen-only compute pass.
// Self-contained 3x3 cross/soft-min-max CAS filter for DLSS post-upscale
// sharpening in both SDR [0, 1] and linear scene-referred HDR.

cbuffer CasConfig : register(b0)
{
    uint kWidth;
    uint kHeight;
    float kSharpness;
    uint kHdrMode;
};

Texture2D<float4> in_texture : register(t0);
RWTexture2D<float4> out_texture : register(u0);

static const float CAS_FP16_MAX = 65504.0f;
static const float CAS_HDR_U_MAX = 0.9961081f; // sqrt(65504) / (1 + sqrt(65504))

float3 CasSanitizeSdr(float3 c)
{
    float3 finite_c = float3(
        isfinite(c.x) ? c.x : 0.0f,
        isfinite(c.y) ? c.y : 0.0f,
        isfinite(c.z) ? c.z : 0.0f
    );
    return saturate(finite_c);
}

float3 CasSanitizeHdr(float3 c)
{
    return float3(
        isfinite(c.x) ? clamp(c.x, 0.0f, CAS_FP16_MAX) : 0.0f,
        isfinite(c.y) ? clamp(c.y, 0.0f, CAS_FP16_MAX) : 0.0f,
        isfinite(c.z) ? clamp(c.z, 0.0f, CAS_FP16_MAX) : 0.0f
    );
}

// Perceptual invertible compression for linear scene-referred HDR:
// maps [0, 65504] monotonically to [0, CAS_HDR_U_MAX] so CAS runs in [0, 1).
float3 CasCompressHdr(float3 c)
{
    float3 s = sqrt(max(c, 0.0f));
    return s / (1.0f + s);
}

float3 CasExpandHdr(float3 u)
{
    float3 clamped = clamp(u, 0.0f, CAS_HDR_U_MAX);
    float3 s = clamped / max(1.0f - clamped, 1e-4f);
    return min(s * s, CAS_FP16_MAX);
}

float3 CasLoad(int2 coord, int2 maxCoord)
{
    int2 c = clamp(coord, int2(0, 0), maxCoord);
    float3 rgb = in_texture.Load(int3(c, 0)).rgb;
#if CAS_HDR_MODE == 1
    return CasCompressHdr(CasSanitizeHdr(rgb));
#else
    return CasSanitizeSdr(rgb);
#endif
}

[numthreads(8, 8, 1)]
void main(uint3 dispatchThreadId : SV_DispatchThreadID)
{
    if (dispatchThreadId.x >= kWidth || dispatchThreadId.y >= kHeight)
    {
        return;
    }

    int2 pos = int2(dispatchThreadId.xy);
    int2 maxCoord = int2((int)kWidth - 1, (int)kHeight - 1);

    float4 centerRaw = in_texture.Load(int3(pos, 0));
    float s = saturate(kSharpness);
    if (s <= 0.0f)
    {
        out_texture[pos] = centerRaw;
        return;
    }

    // 3x3 neighborhood:
    //   a b c
    //   d e f
    //   g h i
    float3 a = CasLoad(pos + int2(-1, -1), maxCoord);
    float3 b = CasLoad(pos + int2( 0, -1), maxCoord);
    float3 c = CasLoad(pos + int2( 1, -1), maxCoord);
    float3 d = CasLoad(pos + int2(-1,  0), maxCoord);
#if CAS_HDR_MODE == 1
    float3 e = CasCompressHdr(CasSanitizeHdr(centerRaw.rgb));
#else
    float3 e = CasSanitizeSdr(centerRaw.rgb);
#endif
    float3 f = CasLoad(pos + int2( 1,  0), maxCoord);
    float3 g = CasLoad(pos + int2(-1,  1), maxCoord);
    float3 h = CasLoad(pos + int2( 0,  1), maxCoord);
    float3 i = CasLoad(pos + int2( 1,  1), maxCoord);

    // Soft min and max (FidelityFX CAS: 5-tap cross + 3x3 neighborhood).
    float3 mnRGB  = min(min(min(d, e), min(f, b)), h);
    float3 mnRGB2 = min(mnRGB, min(min(a, c), min(g, i)));
    mnRGB += mnRGB2;

    float3 mxRGB  = max(max(max(d, e), max(f, b)), h);
    float3 mxRGB2 = max(mxRGB, max(max(a, c), max(g, i)));
    mxRGB += mxRGB2;

    // Smooth minimum distance to signal limit divided by smooth max.
    float3 rcpMRGB = rcp(max(mxRGB, 1e-6f));
    float3 ampRGB = saturate(min(mnRGB, 2.0f - mxRGB) * rcpMRGB);
    ampRGB = sqrt(ampRGB);

    // Filter shape: peak in [-1/8, -1/5], blended smoothly by sharpness s in [0, 1].
    float peak = -rcp(lerp(8.0f, 5.0f, s));
    float3 wRGB = ampRGB * peak;
    float3 rcpWeightRGB = rcp(1.0f + 4.0f * wRGB);

    float3 sharpened = saturate(((b + d + f + h) * wRGB + e) * rcpWeightRGB);
    float3 outU = lerp(e, sharpened, s);

#if CAS_HDR_MODE == 1
    float3 outRgb = CasExpandHdr(outU);
#else
    float3 outRgb = saturate(outU);
#endif

    out_texture[pos] = float4(outRgb, centerRaw.a);
}
