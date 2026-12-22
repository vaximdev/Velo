// mv_flicker.hlsl - In-engine GPU compute motion-vector + depth ABA/ABBA flicker & NaN watchdog
// (`crate::mv_flicker`). Compiled lazily once per pass (`PASS == 0..4`) as `cs_5_1`.
//
// Conventions (matching `mvfg.hlsl`):
// - Motion vectors point FROM newer frame B TO older frame A: A(p + m(p)) = B(p).
// - Depth is stored as `rz` in [0, 1] where 1 = near plane and 0 = far plane.
// - Perceptual luma/chroma:
//   - Raw NaN / Inf / negative / firefly checks run BEFORE tonemapping.
//   - Linear HDR (`F_HDR`) is tonemapped via Reinhard `c / (1 + c)` before Y/Cb/Cr.
//   - SDR / PQ display color uses BT.709 luma `Y = dot(rgb, (0.2126, 0.7152, 0.0722))`.

cbuffer Constants : register(b0)
{
    uint2 color_sz;      // Full-res color dimensions (or HDR texture dims in PASS 4)
    uint2 ring_sz;       // Ring dimensions (min(960, color_w/2) x min(540, color_h/2))
    uint2 mv_sz;         // Active motion-vector grid dimensions
    uint2 depth_sz;      // Depth texture dimensions
    float2 vscale_ring;  // Multiplies raw MV.xy to ring-grid pixels
    float nearp;         // Near plane meters
    float farp;          // Far plane meters
    float aba_thresh;    // Perceptual luma ABA threshold (default 0.075)
    float chroma_thresh; // Chroma ABA threshold (default 0.09)
    uint flags;          // F_* bitmask
    uint stats_offset;   // Byte offset into stats buffer (0 normally; 0 or 64 in PASS 4)
};

// Flag bits
#define F_DEPTH_INVERTED 1u
#define F_HDR            2u
#define F_MVFLIP         4u
#define F_HAS_MV_DEPTH   8u
#define F_HAS_4FRAME     16u
#define F_CLEAR_HDR      32u

// Stats word indices (512-byte buffer = 128 x uint32)
#define W_NAN_PX           0u
#define W_INF_PX           1u
#define W_NEG_PX           2u
#define W_FIREFLY_PX       3u
#define W_MAGENTA_PX       4u
#define W_NEON_PX          5u
#define W_MV_NAN_PX        6u
#define W_MV_ZERO_PX       7u
#define W_DEPTH_ZERO_PX    8u
#define W_LUMA_SUM         9u
#define W_LUMA_SQ_SUM      10u
#define W_MV_MAG_SUM       11u
#define W_TRACKED_VALID    12u
#define W_DISOCCLUDED      13u
#define W_ABA_BRIGHT       14u
#define W_ABA_DARK         15u
#define W_ABA_CHROMA       16u
#define W_ABBA_2F          17u
#define W_BBOX_MIN_X       18u
#define W_BBOX_MIN_Y       19u
#define W_BBOX_MAX_X       20u
#define W_BBOX_MAX_Y       21u
#define W_WORST_KEY        22u
#define W_WORST_YA         23u
#define W_WORST_YB         24u
#define W_WORST_YC         25u
#define W_WORST_ZB         26u
#define W_WORST_MVX        27u
#define W_WORST_MVY        28u
#define W_VALID_COLOR_PX   29u
#define W_VALID_MV_PX      30u
#define W_RESERVED_31      31u
#define W_TILE_BASE        32u // 64 words (8x8 tiles): words 32..95

Texture2D<float4> colorTex : register(t0);
Texture2D<float4> depthTex : register(t1);
Texture2D<float4> mvTex    : register(t2);
Texture2D<float4> histA0   : register(t3); // slot(t-3)
Texture2D<float4> histA    : register(t4); // slot(t-2)
Texture2D<float4> histB    : register(t5); // slot(t-1)
Texture2D<float4> histC    : register(t6); // slot(t)
Texture2D<float2> mvA      : register(t7); // slot(t-2)
Texture2D<float2> mvB      : register(t8); // slot(t-1)
Texture2D<float2> mvC      : register(t9); // slot(t)

RWByteAddressBuffer stats        : register(u0);
RWTexture2D<float4> outLumaDepth : register(u1);
RWTexture2D<float2> outMv        : register(u2);

SamplerState linearClamp : register(s0);

// IEEE-754 exact checks immune to fast-math optimizations in FXC/vkd3d-shader.
bool is_nan_f(float x)
{
    uint u = asuint(x);
    return (u & 0x7F800000u) == 0x7F800000u && (u & 0x007FFFFFu) != 0u;
}

bool is_inf_f(float x)
{
    uint u = asuint(x);
    return (u & 0x7FFFFFFFu) == 0x7F800000u;
}

bool any_nan3(float3 v)
{
    return is_nan_f(v.x) || is_nan_f(v.y) || is_nan_f(v.z);
}

bool any_inf3(float3 v)
{
    return is_inf_f(v.x) || is_inf_f(v.y) || is_inf_f(v.z);
}

float rz_of(float d)
{
    return (flags & F_DEPTH_INVERTED) != 0u ? d : (1.0 - d);
}

// Exact linear depth meters conversion matching `mvfg.hlsl`.
float meters(float rz)
{
    const float n = min(nearp, farp);
    const float f = max(nearp, farp);
    const float far_inf = n / max(rz, 1e-9);
    const float finite = n * f / (n + max(rz, 0.0) * (f - n));
    return rz <= 0.0 ? 1e5 : ((f > 1e6 || f <= n) ? far_inf : finite);
}

float env_diff(float v, float lo, float hi)
{
    if (v > hi)
        return v - hi;
    if (v < lo)
        return v - lo;
    return 0.0;
}

void mark_bbox_and_tile(uint2 p, uint2 grid_sz)
{
    stats.InterlockedMin(W_BBOX_MIN_X * 4u, p.x);
    stats.InterlockedMin(W_BBOX_MIN_Y * 4u, p.y);
    stats.InterlockedMax(W_BBOX_MAX_X * 4u, p.x);
    stats.InterlockedMax(W_BBOX_MAX_Y * 4u, p.y);
    uint tx = min(7u, (p.x * 8u) / max(grid_sz.x, 1u));
    uint ty = min(7u, (p.y * 8u) / max(grid_sz.y, 1u));
    stats.InterlockedAdd((W_TILE_BASE + ty * 8u + tx) * 4u, 1u);
}

#if PASS == 0 // ---------------- PASS_CLEAR ----------------
[numthreads(64, 1, 1)]
void main(uint3 gtid : SV_GroupThreadID)
{
    uint i = gtid.x;
    if ((flags & F_CLEAR_HDR) != 0u)
    {
        // Clear 128-byte HDR scan pair (32 words: 0..15 for hdr_in, 16..31 for hdr_out).
        if (i < 32u)
        {
            uint val = (i == 4u || i == 5u || i == 20u || i == 21u) ? 0xFFFFFFFFu : 0u;
            stats.Store(i * 4u, val);
        }
        return;
    }

    // Clear 512-byte main stats buffer (128 words = 2 words per thread).
    uint v0 = (i == W_BBOX_MIN_X || i == W_BBOX_MIN_Y) ? 0xFFFFFFFFu : 0u;
    stats.Store(i * 4u, v0);
    stats.Store((i + 64u) * 4u, 0u);
}

#elif PASS == 1 // ---------------- PASS_CAPTURE ----------------
groupshared uint gs_nan[64];
groupshared uint gs_inf[64];
groupshared uint gs_neg[64];
groupshared uint gs_firefly[64];
groupshared uint gs_magenta[64];
groupshared uint gs_neon[64];
groupshared uint gs_mv_nan[64];
groupshared uint gs_mv_zero[64];
groupshared uint gs_depth_zero[64];
groupshared uint gs_luma_sum[64];
groupshared uint gs_luma_sq[64];
groupshared uint gs_mv_mag[64];
groupshared uint gs_valid_color[64];
groupshared uint gs_valid_mv[64];

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex)
{
    uint l_nan = 0u;
    uint l_inf = 0u;
    uint l_neg = 0u;
    uint l_firefly = 0u;
    uint l_magenta = 0u;
    uint l_neon = 0u;
    uint l_mv_nan = 0u;
    uint l_mv_zero = 0u;
    uint l_depth_zero = 0u;
    uint l_luma_sum = 0u;
    uint l_luma_sq = 0u;
    uint l_mv_mag = 0u;
    uint l_valid_color = 0u;
    uint l_valid_mv = 0u;

    const bool in_bounds = (id.x < ring_sz.x && id.y < ring_sz.y);
    if (in_bounds)
    {
        const int2 p = int2(id.xy);
        const int2 c_max = max(int2(color_sz) - 1, int2(0, 0));
        const int2 base = int2(
            int((id.x * color_sz.x) / max(ring_sz.x, 1u)),
            int((id.y * color_sz.y) / max(ring_sz.y, 1u))
        );
        const int2 next_base = int2(
            int(((id.x + 1u) * color_sz.x) / max(ring_sz.x, 1u)),
            int(((id.y + 1u) * color_sz.y) / max(ring_sz.y, 1u))
        );
        // Visit the full footprint (2x2 at 1080p, up to 4x4 at 4K) so no single-pixel
        // NaN/Inf/firefly can hide between half-res samples.
        const int step_x = clamp(next_base.x - base.x, 1, 4);
        const int step_y = clamp(next_base.y - base.y, 1, 4);

        float3 ycc_acc = float3(0.0, 0.0, 0.0);
        uint finite_cnt = 0u;
        bool bad_anomaly = false;

        for (int dy = 0; dy < step_y; ++dy)
        {
            for (int dx = 0; dx < step_x; ++dx)
            {
                int2 q = clamp(base + int2(dx, dy), int2(0, 0), c_max);
                float3 raw = colorTex.Load(int3(q, 0)).rgb;

                bool nan_hit = any_nan3(raw);
                bool inf_hit = !nan_hit && any_inf3(raw);
                if (nan_hit)
                {
                    l_nan += 1u;
                    bad_anomaly = true;
                }
                else if (inf_hit)
                {
                    l_inf += 1u;
                    bad_anomaly = true;
                }
                else
                {
                    if (raw.r < -1e-4 || raw.g < -1e-4 || raw.b < -1e-4)
                    {
                        l_neg += 1u;
                    }
                    float peak = max(raw.r, max(raw.g, raw.b));
                    if ((flags & F_HDR) != 0u && peak > 100.0)
                    {
                        l_firefly += 1u;
                        bad_anomaly = true;
                    }

                    float3 rgb;
                    if ((flags & F_HDR) != 0u)
                    {
                        float3 pos = max(raw, float3(0.0, 0.0, 0.0));
                        rgb = pos / (1.0 + pos);
                    }
                    else
                    {
                        rgb = saturate(raw);
                    }

                    if (rgb.r > 0.85 && rgb.g < 0.15 && rgb.b > 0.85)
                    {
                        l_magenta += 1u;
                    }
                    if (rgb.g > 0.95 && rgb.r < 0.05 && rgb.b < 0.05)
                    {
                        l_neon += 1u;
                    }

                    float Y = dot(rgb, float3(0.2126, 0.7152, 0.0722));
                    float Cb = rgb.b - Y;
                    float Cr = rgb.r - Y;
                    ycc_acc += float3(Y, Cb, Cr);
                    finite_cnt += 1u;
                }
            }
        }

        if (bad_anomaly)
        {
            mark_bbox_and_tile(id.xy, ring_sz);
        }

        float3 ycc = finite_cnt > 0u ? (ycc_acc / float(finite_cnt)) : float3(0.0, 0.0, 0.0);
        if (finite_cnt > 0u)
        {
            uint y255 = uint(saturate(ycc.x) * 255.0 + 0.5);
            l_luma_sum = y255;
            l_luma_sq = y255 * y255;
            l_valid_color = 1u;
        }

        float best_rz = 0.0;
        float2 mv_ring = float2(0.0, 0.0);

        if ((flags & F_HAS_MV_DEPTH) != 0u && mv_sz.x > 0u && mv_sz.y > 0u && depth_sz.x > 0u && depth_sz.y > 0u)
        {
            const int2 d_max = max(int2(depth_sz) - 1, int2(0, 0));
            const int2 m_max = max(int2(mv_sz) - 1, int2(0, 0));
            const int2 mv_base = int2(
                int((id.x * mv_sz.x) / max(ring_sz.x, 1u)),
                int((id.y * mv_sz.y) / max(ring_sz.y, 1u))
            );
            const int2 mv_next = int2(
                int(((id.x + 1u) * mv_sz.x) / max(ring_sz.x, 1u)),
                int(((id.y + 1u) * mv_sz.y) / max(ring_sz.y, 1u))
            );
            const int mv_sx = clamp(mv_next.x - mv_base.x, 1, 4);
            const int mv_sy = clamp(mv_next.y - mv_base.y, 1, 4);

            best_rz = -1.0;
            int2 best_q = mv_base;
            for (int dy = 0; dy < mv_sy; ++dy)
            {
                for (int dx = 0; dx < mv_sx; ++dx)
                {
                    int2 q = mv_base + int2(dx, dy);
                    int2 qd = clamp(q, int2(0, 0), d_max);
                    float d_raw = depthTex.Load(int3(qd, 0)).x;
                    float rz = (is_nan_f(d_raw) || is_inf_f(d_raw)) ? 0.0 : saturate(rz_of(d_raw));
                    if (rz > best_rz)
                    {
                        best_rz = rz;
                        best_q = q;
                    }
                }
            }
            if (best_rz < 0.0)
            {
                best_rz = 0.0;
            }
            if (best_rz <= 1e-6)
            {
                l_depth_zero = 1u;
            }

            int2 qm = clamp(best_q, int2(0, 0), m_max);
            float2 raw_mv = mvTex.Load(int3(qm, 0)).xy;
            if (is_nan_f(raw_mv.x) || is_nan_f(raw_mv.y) || is_inf_f(raw_mv.x) || is_inf_f(raw_mv.y))
            {
                l_mv_nan = 1u;
                mv_ring = float2(0.0, 0.0);
            }
            else
            {
                mv_ring = raw_mv * vscale_ring;
                if ((flags & F_MVFLIP) != 0u)
                {
                    mv_ring = -mv_ring;
                }
                float mag = length(mv_ring);
                if (mag < 0.01)
                {
                    l_mv_zero = 1u;
                }
                l_mv_mag = min(1023u, uint(mag * 16.0 + 0.5));
                l_valid_mv = 1u;
            }
        }

        outLumaDepth[p] = float4(ycc.x, ycc.y, ycc.z, best_rz);
        outMv[p] = mv_ring;
    }

    gs_nan[gi] = l_nan;
    gs_inf[gi] = l_inf;
    gs_neg[gi] = l_neg;
    gs_firefly[gi] = l_firefly;
    gs_magenta[gi] = l_magenta;
    gs_neon[gi] = l_neon;
    gs_mv_nan[gi] = l_mv_nan;
    gs_mv_zero[gi] = l_mv_zero;
    gs_depth_zero[gi] = l_depth_zero;
    gs_luma_sum[gi] = l_luma_sum;
    gs_luma_sq[gi] = l_luma_sq;
    gs_mv_mag[gi] = l_mv_mag;
    gs_valid_color[gi] = l_valid_color;
    gs_valid_mv[gi] = l_valid_mv;
    GroupMemoryBarrierWithGroupSync();

    [unroll]
    for (uint s = 32u; s > 0u; s >>= 1u)
    {
        if (gi < s)
        {
            gs_nan[gi] += gs_nan[gi + s];
            gs_inf[gi] += gs_inf[gi + s];
            gs_neg[gi] += gs_neg[gi + s];
            gs_firefly[gi] += gs_firefly[gi + s];
            gs_magenta[gi] += gs_magenta[gi + s];
            gs_neon[gi] += gs_neon[gi + s];
            gs_mv_nan[gi] += gs_mv_nan[gi + s];
            gs_mv_zero[gi] += gs_mv_zero[gi + s];
            gs_depth_zero[gi] += gs_depth_zero[gi + s];
            gs_luma_sum[gi] += gs_luma_sum[gi + s];
            gs_luma_sq[gi] += gs_luma_sq[gi + s];
            gs_mv_mag[gi] += gs_mv_mag[gi + s];
            gs_valid_color[gi] += gs_valid_color[gi + s];
            gs_valid_mv[gi] += gs_valid_mv[gi + s];
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (gi == 0u)
    {
        if (gs_nan[0] != 0u) stats.InterlockedAdd(W_NAN_PX * 4u, gs_nan[0]);
        if (gs_inf[0] != 0u) stats.InterlockedAdd(W_INF_PX * 4u, gs_inf[0]);
        if (gs_neg[0] != 0u) stats.InterlockedAdd(W_NEG_PX * 4u, gs_neg[0]);
        if (gs_firefly[0] != 0u) stats.InterlockedAdd(W_FIREFLY_PX * 4u, gs_firefly[0]);
        if (gs_magenta[0] != 0u) stats.InterlockedAdd(W_MAGENTA_PX * 4u, gs_magenta[0]);
        if (gs_neon[0] != 0u) stats.InterlockedAdd(W_NEON_PX * 4u, gs_neon[0]);
        if (gs_mv_nan[0] != 0u) stats.InterlockedAdd(W_MV_NAN_PX * 4u, gs_mv_nan[0]);
        if (gs_mv_zero[0] != 0u) stats.InterlockedAdd(W_MV_ZERO_PX * 4u, gs_mv_zero[0]);
        if (gs_depth_zero[0] != 0u) stats.InterlockedAdd(W_DEPTH_ZERO_PX * 4u, gs_depth_zero[0]);
        if (gs_luma_sum[0] != 0u) stats.InterlockedAdd(W_LUMA_SUM * 4u, gs_luma_sum[0]);
        // Shift group luma^2 sum right by 4 (div by 16) so 960x540*255^2 never overflows u32.
        uint sq_scaled = (gs_luma_sq[0] + 8u) >> 4u;
        if (sq_scaled != 0u) stats.InterlockedAdd(W_LUMA_SQ_SUM * 4u, sq_scaled);
        if (gs_mv_mag[0] != 0u) stats.InterlockedAdd(W_MV_MAG_SUM * 4u, gs_mv_mag[0]);
        if (gs_valid_color[0] != 0u) stats.InterlockedAdd(W_VALID_COLOR_PX * 4u, gs_valid_color[0]);
        if (gs_valid_mv[0] != 0u) stats.InterlockedAdd(W_VALID_MV_PX * 4u, gs_valid_mv[0]);
    }
}

#elif PASS == 2 // ---------------- PASS_ANALYZE ----------------
groupshared uint gs_tracked[64];
groupshared uint gs_disocc[64];
groupshared uint gs_aba_bright[64];
groupshared uint gs_aba_dark[64];
groupshared uint gs_aba_chroma[64];
groupshared uint gs_abba[64];

void env3x3_ycc(Texture2D<float4> tex, int2 center, int2 lim, out float3 lo, out float3 hi)
{
    lo = float3(1e9, 1e9, 1e9);
    hi = float3(-1e9, -1e9, -1e9);
    [unroll]
    for (int dy = -1; dy <= 1; ++dy)
    {
        [unroll]
        for (int dx = -1; dx <= 1; ++dx)
        {
            int2 q = clamp(center + int2(dx, dy), int2(0, 0), lim);
            float3 v = tex.Load(int3(q, 0)).xyz;
            lo = min(lo, v);
            hi = max(hi, v);
        }
    }
}

void env3x3_y(Texture2D<float4> tex, int2 center, int2 lim, out float lo, out float hi)
{
    lo = 1e9;
    hi = -1e9;
    [unroll]
    for (int dy = -1; dy <= 1; ++dy)
    {
        [unroll]
        for (int dx = -1; dx <= 1; ++dx)
        {
            int2 q = clamp(center + int2(dx, dy), int2(0, 0), lim);
            float v = tex.Load(int3(q, 0)).x;
            lo = min(lo, v);
            hi = max(hi, v);
        }
    }
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex)
{
    uint l_tracked = 0u;
    uint l_disocc = 0u;
    uint l_aba_bright = 0u;
    uint l_aba_dark = 0u;
    uint l_aba_chroma = 0u;
    uint l_abba = 0u;

    const int2 p = int2(id.xy);
    const bool interior = (p.x >= 1 && p.y >= 1 && p.x < int(ring_sz.x) - 1 && p.y < int(ring_sz.y) - 1);

    if (interior)
    {
        const float2 rsz_f = float2(ring_sz);
        const float2 inv_rsz = 1.0 / max(rsz_f, float2(1.0, 1.0));
        const int2 lim = int2(ring_sz) - 1;
        const float2 pf = float2(p);

        float4 sB = histB.Load(int3(p, 0));
        float2 mv_B = mvB.Load(int3(p, 0)).xy;

        // Backward track B -> A: A(p + mv_B(p)) = B(p)
        float2 p_A = pf + mv_B;
        bool in_A = (p_A.x >= 1.0 && p_A.y >= 1.0 && p_A.x <= rsz_f.x - 2.0 && p_A.y <= rsz_f.y - 2.0);

        // Forward track B -> C via fixed-point inversion + cycle check
        float2 q0 = clamp(pf - mv_B, float2(0.0, 0.0), rsz_f - 1.0);
        float2 mvC_q0 = mvC.SampleLevel(linearClamp, (q0 + 0.5) * inv_rsz, 0.0).xy;
        float2 q1 = pf - mvC_q0;
        bool in_C = (q1.x >= 1.0 && q1.y >= 1.0 && q1.x <= rsz_f.x - 2.0 && q1.y <= rsz_f.y - 2.0);

        bool track_ok = false;
        if (in_A && in_C)
        {
            float2 mvC_q1 = mvC.SampleLevel(linearClamp, (q1 + 0.5) * inv_rsz, 0.0).xy;
            float cycle_err = length((q1 + mvC_q1) - pf);
            if (cycle_err <= 1.5)
            {
                int2 iA = clamp(int2(round(p_A)), int2(0, 0), lim);
                int2 iC = clamp(int2(round(q1)), int2(0, 0), lim);
                float rz_B = sB.w;
                float rz_A = histA.Load(int3(iA, 0)).w;
                float rz_C = histC.Load(int3(iC, 0)).w;

                bool sky_all = (rz_B <= 1e-6 && rz_A <= 1e-6 && rz_C <= 1e-6);
                bool depth_ok = sky_all;
                if (!sky_all && rz_B > 1e-6 && rz_A > 1e-6 && rz_C > 1e-6)
                {
                    float z_B = meters(rz_B);
                    float z_A = meters(rz_A);
                    float z_C = meters(rz_C);
                    bool ok_BA = abs(z_B - z_A) / max(max(z_B, z_A), 0.5) <= 0.08;
                    bool ok_BC = abs(z_B - z_C) / max(max(z_B, z_C), 0.5) <= 0.08;
                    depth_ok = ok_BA && ok_BC;
                }

                if (depth_ok)
                {
                    track_ok = true;
                    l_tracked = 1u;

                    float3 loA, hiA, loC, hiC;
                    env3x3_ycc(histA, iA, lim, loA, hiA);
                    env3x3_ycc(histC, iC, lim, loC, hiC);

                    float3 yccA = histA.SampleLevel(linearClamp, (p_A + 0.5) * inv_rsz, 0.0).xyz;
                    float3 yccC = histC.SampleLevel(linearClamp, (q1 + 0.5) * inv_rsz, 0.0).xyz;

                    float Y_A = yccA.x;
                    float Y_B = sB.x;
                    float Y_C = yccC.x;

                    float d_BA = env_diff(Y_B, loA.x, hiA.x);
                    float d_BC = env_diff(Y_B, loC.x, hiC.x);
                    float agree_AC = max(abs(env_diff(Y_A, loC.x, hiC.x)), abs(env_diff(Y_C, loA.x, hiA.x)));

                    bool any_anomaly = false;
                    float best_spike = 0.0;

                    if (d_BA * d_BC > 0.0)
                    {
                        float spike = min(abs(d_BA), abs(d_BC));
                        if (spike >= aba_thresh && spike >= 2.0 * agree_AC)
                        {
                            if (d_BA > 0.0)
                                l_aba_bright = 1u;
                            else
                                l_aba_dark = 1u;
                            any_anomaly = true;
                            best_spike = max(best_spike, spike);
                        }
                    }

                    // Chroma ABA check on Cb and Cr
                    float dCb_BA = env_diff(sB.y, loA.y, hiA.y);
                    float dCb_BC = env_diff(sB.y, loC.y, hiC.y);
                    float agree_Cb = max(abs(env_diff(yccA.y, loC.y, hiC.y)), abs(env_diff(yccC.y, loA.y, hiA.y)));
                    float spike_Cb = (dCb_BA * dCb_BC > 0.0) ? min(abs(dCb_BA), abs(dCb_BC)) : 0.0;

                    float dCr_BA = env_diff(sB.z, loA.z, hiA.z);
                    float dCr_BC = env_diff(sB.z, loC.z, hiC.z);
                    float agree_Cr = max(abs(env_diff(yccA.z, loC.z, hiC.z)), abs(env_diff(yccC.z, loA.z, hiA.z)));
                    float spike_Cr = (dCr_BA * dCr_BC > 0.0) ? min(abs(dCr_BA), abs(dCr_BC)) : 0.0;

                    if ((spike_Cb >= chroma_thresh && spike_Cb >= 2.0 * agree_Cb)
                        || (spike_Cr >= chroma_thresh && spike_Cr >= 2.0 * agree_Cr))
                    {
                        l_aba_chroma = 1u;
                        any_anomaly = true;
                    }

                    // 4-frame ABBA 2-frame drop/flash check: A0(t-3), B1=A(t-2), B2=B(t-1), C(t)
                    if ((flags & F_HAS_4FRAME) != 0u)
                    {
                        float2 mv_B1 = mvA.SampleLevel(linearClamp, (p_A + 0.5) * inv_rsz, 0.0).xy;
                        float2 p_A0 = p_A + mv_B1;
                        if (p_A0.x >= 1.0 && p_A0.y >= 1.0 && p_A0.x <= rsz_f.x - 2.0 && p_A0.y <= rsz_f.y - 2.0)
                        {
                            int2 iA0 = clamp(int2(round(p_A0)), int2(0, 0), lim);
                            float rz_A0 = histA0.Load(int3(iA0, 0)).w;
                            bool sky_0 = (rz_A <= 1e-6 && rz_A0 <= 1e-6);
                            bool depth_ok_0 = sky_0;
                            if (!sky_0 && rz_A > 1e-6 && rz_A0 > 1e-6)
                            {
                                float z_A = meters(rz_A);
                                float z_A0 = meters(rz_A0);
                                depth_ok_0 = abs(z_A - z_A0) / max(max(z_A, z_A0), 0.5) <= 0.08;
                            }
                            if (depth_ok_0)
                            {
                                float loA0, hiA0;
                                env3x3_y(histA0, iA0, lim, loA0, hiA0);
                                float Y_A0 = histA0.SampleLevel(linearClamp, (p_A0 + 0.5) * inv_rsz, 0.0).x;
                                float agree_A0C = max(abs(env_diff(Y_A0, loC.x, hiC.x)), abs(env_diff(Y_C, loA0, hiA0)));

                                float d_B1_A0 = env_diff(Y_A, loA0, hiA0);
                                float d_B1_C  = env_diff(Y_A, loC.x, hiC.x);
                                float d_B2_A0 = env_diff(Y_B, loA0, hiA0);
                                float d_B2_C  = env_diff(Y_B, loC.x, hiC.x);

                                if (d_B1_A0 * d_B1_C > 0.0 && d_B1_A0 * d_B2_A0 > 0.0 && d_B1_A0 * d_B2_C > 0.0)
                                {
                                    float spike_abba = min(min(abs(d_B1_A0), abs(d_B1_C)), min(abs(d_B2_A0), abs(d_B2_C)));
                                    if (spike_abba >= aba_thresh && spike_abba >= 2.0 * agree_A0C)
                                    {
                                        l_abba = 1u;
                                        any_anomaly = true;
                                        best_spike = max(best_spike, spike_abba);
                                    }
                                }
                            }
                        }
                    }

                    if (any_anomaly)
                    {
                        mark_bbox_and_tile(id.xy, ring_sz);
                        if (best_spike > 0.0)
                        {
                            uint spike_q = min(1023u, uint(saturate(best_spike) * 1023.0 + 0.5));
                            uint key = (spike_q << 22u) | ((uint(p.y) & 0x7FFu) << 11u) | (uint(p.x) & 0x7FFu);
                            stats.InterlockedMax(W_WORST_KEY * 4u, key);
                        }
                    }
                }
            }
        }

        if (!track_ok)
        {
            l_disocc = 1u;
        }
    }

    gs_tracked[gi] = l_tracked;
    gs_disocc[gi] = l_disocc;
    gs_aba_bright[gi] = l_aba_bright;
    gs_aba_dark[gi] = l_aba_dark;
    gs_aba_chroma[gi] = l_aba_chroma;
    gs_abba[gi] = l_abba;
    GroupMemoryBarrierWithGroupSync();

    [unroll]
    for (uint s = 32u; s > 0u; s >>= 1u)
    {
        if (gi < s)
        {
            gs_tracked[gi] += gs_tracked[gi + s];
            gs_disocc[gi] += gs_disocc[gi + s];
            gs_aba_bright[gi] += gs_aba_bright[gi + s];
            gs_aba_dark[gi] += gs_aba_dark[gi + s];
            gs_aba_chroma[gi] += gs_aba_chroma[gi + s];
            gs_abba[gi] += gs_abba[gi + s];
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (gi == 0u)
    {
        if (gs_tracked[0] != 0u) stats.InterlockedAdd(W_TRACKED_VALID * 4u, gs_tracked[0]);
        if (gs_disocc[0] != 0u) stats.InterlockedAdd(W_DISOCCLUDED * 4u, gs_disocc[0]);
        if (gs_aba_bright[0] != 0u) stats.InterlockedAdd(W_ABA_BRIGHT * 4u, gs_aba_bright[0]);
        if (gs_aba_dark[0] != 0u) stats.InterlockedAdd(W_ABA_DARK * 4u, gs_aba_dark[0]);
        if (gs_aba_chroma[0] != 0u) stats.InterlockedAdd(W_ABA_CHROMA * 4u, gs_aba_chroma[0]);
        if (gs_abba[0] != 0u) stats.InterlockedAdd(W_ABBA_2F * 4u, gs_abba[0]);
    }
}

#elif PASS == 3 // ---------------- PASS_WORST_SAMPLE ----------------
[numthreads(1, 1, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint key = stats.Load(W_WORST_KEY * 4u);
    if (key == 0u)
        return;

    const int2 lim = max(int2(ring_sz) - 1, int2(0, 0));
    const int2 p = clamp(int2(int(key & 0x7FFu), int((key >> 11u) & 0x7FFu)), int2(0, 0), lim);
    const float2 rsz_f = float2(ring_sz);
    const float2 inv_rsz = 1.0 / max(rsz_f, float2(1.0, 1.0));
    const float2 pf = float2(p);

    float4 sB = histB.Load(int3(p, 0));
    float2 mv_B = mvB.Load(int3(p, 0)).xy;
    float2 p_A = clamp(pf + mv_B, float2(0.0, 0.0), rsz_f - 1.0);
    float2 q0 = clamp(pf - mv_B, float2(0.0, 0.0), rsz_f - 1.0);
    float2 mvC_q0 = mvC.SampleLevel(linearClamp, (q0 + 0.5) * inv_rsz, 0.0).xy;
    float2 q1 = clamp(pf - mvC_q0, float2(0.0, 0.0), rsz_f - 1.0);

    float Y_A = histA.SampleLevel(linearClamp, (p_A + 0.5) * inv_rsz, 0.0).x;
    float Y_B = sB.x;
    float Y_C = histC.SampleLevel(linearClamp, (q1 + 0.5) * inv_rsz, 0.0).x;
    float z_B = meters(sB.w);

    stats.Store(W_WORST_YA * 4u, asuint(Y_A));
    stats.Store(W_WORST_YB * 4u, asuint(Y_B));
    stats.Store(W_WORST_YC * 4u, asuint(Y_C));
    stats.Store(W_WORST_ZB * 4u, asuint(z_B));
    stats.Store(W_WORST_MVX * 4u, asuint(mv_B.x));
    stats.Store(W_WORST_MVY * 4u, asuint(mv_B.y));
}

#elif PASS == 4 // ---------------- PASS_HDR_SCAN ----------------
groupshared uint gs_h_nan[64];
groupshared uint gs_h_inf[64];
groupshared uint gs_h_neg[64];
groupshared uint gs_h_ff[64];

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex)
{
    uint l_nan = 0u;
    uint l_inf = 0u;
    uint l_neg = 0u;
    uint l_ff = 0u;

    const uint2 base = id.xy * 2u;
    bool hit = false;
    uint2 hit_xy = base;

    [unroll]
    for (uint dy = 0u; dy < 2u; ++dy)
    {
        [unroll]
        for (uint dx = 0u; dx < 2u; ++dx)
        {
            uint2 q = base + uint2(dx, dy);
            if (q.x < color_sz.x && q.y < color_sz.y)
            {
                float3 c = colorTex.Load(int3(int2(q), 0)).rgb;
                bool nan_hit = any_nan3(c);
                bool inf_hit = !nan_hit && any_inf3(c);
                if (nan_hit)
                {
                    l_nan += 1u;
                    hit = true;
                    hit_xy = q;
                }
                else if (inf_hit)
                {
                    l_inf += 1u;
                    hit = true;
                    hit_xy = q;
                }
                else
                {
                    if (c.r < -1e-4 || c.g < -1e-4 || c.b < -1e-4)
                    {
                        l_neg += 1u;
                    }
                    if (max(c.r, max(c.g, c.b)) > 65504.0)
                    {
                        l_ff += 1u;
                        hit = true;
                        hit_xy = q;
                    }
                }
            }
        }
    }

    if (hit)
    {
        stats.InterlockedMin(stats_offset + 16u, hit_xy.x);
        stats.InterlockedMin(stats_offset + 20u, hit_xy.y);
        stats.InterlockedMax(stats_offset + 24u, hit_xy.x);
        stats.InterlockedMax(stats_offset + 28u, hit_xy.y);
    }

    gs_h_nan[gi] = l_nan;
    gs_h_inf[gi] = l_inf;
    gs_h_neg[gi] = l_neg;
    gs_h_ff[gi] = l_ff;
    GroupMemoryBarrierWithGroupSync();

    [unroll]
    for (uint s = 32u; s > 0u; s >>= 1u)
    {
        if (gi < s)
        {
            gs_h_nan[gi] += gs_h_nan[gi + s];
            gs_h_inf[gi] += gs_h_inf[gi + s];
            gs_h_neg[gi] += gs_h_neg[gi + s];
            gs_h_ff[gi] += gs_h_ff[gi + s];
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (gi == 0u)
    {
        if (gs_h_nan[0] != 0u) stats.InterlockedAdd(stats_offset + 0u, gs_h_nan[0]);
        if (gs_h_inf[0] != 0u) stats.InterlockedAdd(stats_offset + 4u, gs_h_inf[0]);
        if (gs_h_neg[0] != 0u) stats.InterlockedAdd(stats_offset + 8u, gs_h_neg[0]);
        if (gs_h_ff[0] != 0u) stats.InterlockedAdd(stats_offset + 12u, gs_h_ff[0]);
    }
}
#endif
