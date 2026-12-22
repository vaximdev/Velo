// SPDX-License-Identifier: GPL-3.0-or-later
// The HDR tone mapping of the title's final composite as one function of our own code: what
// velo joins into the composite the translator makes on the player's PC, at the composite's
// sample of its second grading LUT (console 0x1118 in 7c649c422f6208e4). Nothing of the title's
// program is in this file: the values it works on are handed to it.
//
// Composite tone mapping code is GPL-3.0-or-later. The RenoDX library in renodx/ is MIT.
//
//   lut_result   the composite's own sample of the LUT (what it would go on with)
//   ungraded     the picture before the grade (the composite's three registers at the join)
//   grade_log    the three values the composite scales by 14 before the LUT's coordinates
//   lut_scale, lut_offset   the LUT coordinate's scale and offset as the composite has them
//   lut, lut_sampler        the LUT and the sampler the composite samples it with
//   is_hdr       the composite's own flag that the display is HDR
//   position     the pixel (for the debug marker of tone map types 10 and above)
// Returns what the composite goes on with in place of lut_result.

// ============================================================================
// RenoDX Pre-UI Linear AP1 HDR Tonemapper & Color Grading (register b13, space50)
// ============================================================================
cbuffer RenoDXConfig : register(b13, space50)
{
    float rdx_tone_map_type;        // 0=Vanilla, 1=RenoDRT, 2=ACES, 3=DICE, 4=Reinhard
    float rdx_peak_nits;            // Target display peak brightness (nits)
    float rdx_game_nits;            // Game paper white brightness (nits, ref 203)
    uint  rdx_heap_view_slot;       // Host velo heap_view_slot (e.g. 606783; auto-detected from DXIL)
    float rdx_exposure;             // Linear exposure multiplier (1.0 = neutral)
    float rdx_highlights;           // Highlight gain/power (1.0 = neutral)
    float rdx_shadows;              // Shadow lift/depth (1.0 = neutral)
    float rdx_contrast;             // Contrast around 18% mid-gray (1.0 = neutral)
    float rdx_saturation;           // Global saturation (1.0 = neutral)
    float rdx_highlight_saturation; // Highlight chroma boost/rolloff (1.0 = neutral)
    float rdx_blowout;              // Highlight desaturation / blowout (0.0..1.0)
    float rdx_flare;                // Smooth black-floor / flare fix (0.0..1.0)
    float rdx_hue_correction;       // Hue preservation toward reference (0.0..1.0)
    float rdx_color_grade_strength; // 3D LUT color grade strength (0.0..1.0)
    float rdx_vignette_strength;    // HDR vignette strength (0.0=removed, 1.0=vanilla)
    float rdx_flags;                // > 0.5 = active
    // RenoDX's own (tone mapper 5, clshortfuse/renodx's RenoDRT through its tonemap::config::Apply):
    float rdx_white_clip;           // RenoDRT's white clip (100 = RenoDX's default)
    float rdx_gamma_correction;     // 0 none, 1 sRGB to 2.2, 2 sRGB to 2.4
    float rdx_hue_processor;        // 0 OKLab, 1 ICtCp, 2 darktable UCS
    float rdx_per_channel;          // > 0.5: per-channel tone mapping (RenoDX's "Per Channel")
    // RenoDX's upgrade (tone mappers 5 and 6, renodx::draw's ComputeUntonemappedGraded): its per-channel
    // corrections of the game's graded colour toward the scene, and the upgrade itself on or off.
    float rdx_blowout_restoration;  // RenoDX "Blowout Restoration" (0..1; reference default 0.2)
    float rdx_saturation_correction;// RenoDX "Saturation Correction" (chrominance, 0..1; default 1)
    float rdx_grade_hue_correction; // RenoDX "Hue Correction" of the grade (0..1; default 0.2)
    float rdx_renodx_upgrade;       // > 0.5: RenoDX's upgrade; else composite LUT2 decompression (A/B)
    float4 rdx_reserved1;
    float4 rdx_reserved2;
};

// RenoDX's shader library (renodx/, MIT, SOURCE.txt there), for tone mapper 5.
#include "renodx/color.hlsl"
#include "renodx/math.hlsl"
#include "renodx/tonemap.hlsl"
#include "renodx/draw.hlsl"
#include "renodx/tonemap/psychov/test22.hlsl"

static const float3 RDX_AP1_LUMA = float3(0.272228718f, 0.674081683f, 0.0536895208f);

// Safe raw-buffer byte offset matching velo-shader's unsigned wrap guard + 2^31-64 clamp
uint rdx_safe_raw_off(uint base_off, uint field_off)
{
    uint sum = base_off + field_off;
    return min((sum < base_off) ? field_off : sum, 2147483584u);
}

// Legacy multiply (0 * Inf = 0, matching console v_mul_legacy_f32 for reverse-Z sky depth = +Inf)
float rdx_mul_legacy(float a, float b)
{
    return (a == 0.0f || b == 0.0f) ? 0.0f : (a * b);
}

float rdx_luma(float3 c)
{
    return dot(c, RDX_AP1_LUMA);
}

// Map all non-finite channels to zero before tone mapping.
float3 rdx_sanitize(float3 c)
{
    c.x = isfinite(c.x) ? clamp(c.x, 0.0f, 65504.0f) : 0.0f;
    c.y = isfinite(c.y) ? clamp(c.y, 0.0f, 65504.0f) : 0.0f;
    c.z = isfinite(c.z) ? clamp(c.z, 0.0f, 65504.0f) : 0.0f;
    return c;
}

// Luma- & hue-preserving saturation that never pushes channels negative (M4)
float3 rdx_apply_saturation(float3 c, float y, float sat)
{
    if (sat <= 1.0f)
    {
        return max(lerp(float3(y, y, y), c, max(sat, 0.0f)), 0.0f);
    }
    float min_c = min(c.r, min(c.g, c.b));
    float max_sat = (y > min_c + 1e-6f) ? (y / (y - min_c)) : sat;
    float eff_sat = min(sat, max_sat);
    return max(lerp(float3(y, y, y), c, eff_sat), 0.0f);
}

// Combine per-channel and luminance-preserving curves without EVER exceeding peak on saturated primaries (C4)
// and apply optional highlight blowout uniformly across all tone mappers (M2)
float3 rdx_finish_tonemap(float3 by_chan, float3 by_luma, float y_tm, float peak, float blowout, float hue_corr)
{
    // Clamp by_luma along constant-luminance axis toward neutral y_tm so max(r,g,b) <= peak
    float max_l = max(by_luma.r, max(by_luma.g, by_luma.b));
    float3 by_luma_safe = by_luma;
    if (max_l > peak && max_l > y_tm + 1e-6f)
    {
        float t = saturate((peak - y_tm) / (max_l - y_tm));
        by_luma_safe = lerp(float3(y_tm, y_tm, y_tm), by_luma, t);
    }
    by_luma_safe = clamp(by_luma_safe, 0.0f, peak);
    by_chan = clamp(by_chan, 0.0f, peak);

    // Blend between natural per-channel rolloff and luminance/hue-preserving rolloff (guaranteed <= peak)
    float3 res = lerp(by_chan, by_luma_safe, saturate(hue_corr));

    // Optional highlight blowout (desaturate very bright highlights toward white)
    if (blowout > 0.001f && y_tm > 0.18f)
    {
        float y_res = max(rdx_luma(res), 0.0f);
        float t = saturate((y_res - 0.18f) / max(peak - 0.18f, 0.1f));
        res = lerp(res, float3(y_res, y_res, y_res), saturate(blowout * t * t));
    }
    return clamp(res, 0.0f, peak);
}

// Smooth high-headroom RenoDRT rational highlight rolloff:
// 1:1 linear through mid-gray (0.18), paper white (1.0), and bright diffuse highlights up to 65% of peak
// (e.g. 520 nits on an 800-nit display), then C1-smooth rational shoulder reaching true peak cleanly.
float rdx_renodrt_scalar(float x, float peak, float white_clip)
{
    x = max(x, 0.0f);
    float shoulder = peak * 0.65f;
    if (x <= shoulder) return x;
    float d = max(peak - shoulder, 1e-4f);
    float wc = max(white_clip, peak * 2.5f);
    float u = (x - shoulder) / d;
    float w = max((wc - shoulder) / d, 1.5f);
    float y = (u * (1.0f + u / (w * w))) / (1.0f + u);
    return shoulder + d * min(y, 1.0f);
}

float3 rdx_tonemap_renodrt(float3 c, float peak, float blowout, float hue_corr)
{
    float y = max(rdx_luma(c), 0.0f);
    float y_tm = rdx_renodrt_scalar(y, peak, 10.0f);
    float3 by_luma = (y > 1e-6f) ? (c * (y_tm / y)) : float3(0.0f, 0.0f, 0.0f);
    float3 by_chan = float3(
        rdx_renodrt_scalar(c.r, peak, 10.0f),
        rdx_renodrt_scalar(c.g, peak, 10.0f),
        rdx_renodrt_scalar(c.b, peak, 10.0f)
    );
    return rdx_finish_tonemap(by_chan, by_luma, y_tm, peak, blowout, hue_corr);
}

// High-headroom ACES-inspired filmic curve: rich shadow toe (1.10), exact f(0.18)=0.18,
// crisp midtone punch, and smooth shoulder scaling cleanly to true peak across 200-4000 nits.
float rdx_aces_scalar(float x, float peak)
{
    x = max(x, 0.0f);
    const float toe = 1.10f;
    if (x <= 0.18f)
    {
        return 0.18f * pow(max(x / 0.18f, 0.0f), toe);
    }
    float xs = 0.18f + (x - 0.18f) * toe;
    float sh = peak * 0.45f;
    if (xs <= sh) return xs;
    float d = max(peak - sh, 1e-4f);
    float wc = max(12.0f, peak * 3.0f);
    float u = (xs - sh) / d;
    float w = max((wc - sh) / d, 1.5f);
    float y = (u * (1.0f + u / (w * w))) / (1.0f + u);
    return sh + d * min(y, 1.0f);
}

float3 rdx_tonemap_aces(float3 c, float peak, float blowout, float hue_corr)
{
    float y = max(rdx_luma(c), 0.0f);
    float y_tm = rdx_aces_scalar(y, peak);
    float3 by_luma = (y > 1e-6f) ? (c * (y_tm / y)) : float3(0.0f, 0.0f, 0.0f);
    float3 by_chan = float3(
        rdx_aces_scalar(c.r, peak),
        rdx_aces_scalar(c.g, peak),
        rdx_aces_scalar(c.b, peak)
    );
    return rdx_finish_tonemap(by_chan, by_luma, y_tm, peak, blowout, hue_corr);
}

// True Frostbite/RenoDX DICE HDR shoulder: 1:1 linear up to 50% of peak (400 nits on 800-nit display),
// smooth C1 exponential rolloff to peak.
float rdx_dice_scalar(float x, float peak)
{
    x = max(x, 0.0f);
    float start = peak * 0.50f;
    if (x <= start) return x;
    float d = max(peak - start, 1e-4f);
    return start + d * (1.0f - exp(-(x - start) / d));
}

float3 rdx_tonemap_dice(float3 c, float peak, float blowout, float hue_corr)
{
    float y = max(rdx_luma(c), 0.0f);
    float y_tm = rdx_dice_scalar(y, peak);
    float3 by_luma = (y > 1e-6f) ? (c * (y_tm / y)) : float3(0.0f, 0.0f, 0.0f);
    float3 by_chan = float3(
        rdx_dice_scalar(c.r, peak),
        rdx_dice_scalar(c.g, peak),
        rdx_dice_scalar(c.b, peak)
    );
    return rdx_finish_tonemap(by_chan, by_luma, y_tm, peak, blowout, hue_corr);
}

// Extended Reinhard: 1:1 linear through mid-gray (0.18) and diffuse white (0.35*peak),
// soft classic Reinhard rolloff scaling cleanly to true peak across 200-4000 nits.
float rdx_reinhard_scalar(float x, float peak)
{
    x = max(x, 0.0f);
    float sh = min(peak * 0.35f, 1.0f);
    if (x <= sh) return x;
    float d = max(peak - sh, 1e-4f);
    float wc = max(10.0f, peak * 2.5f);
    float u = (x - sh) / d;
    float w = max((wc - sh) / d, 1.5f);
    float y = (u * (1.0f + u / (w * w))) / (1.0f + u);
    return sh + d * min(y, 1.0f);
}

float3 rdx_tonemap_reinhard(float3 c, float peak, float blowout, float hue_corr)
{
    float y = max(rdx_luma(c), 0.0f);
    float y_tm = rdx_reinhard_scalar(y, peak);
    float3 by_luma = (y > 1e-6f) ? (c * (y_tm / y)) : float3(0.0f, 0.0f, 0.0f);
    float3 by_chan = float3(
        rdx_reinhard_scalar(c.r, peak),
        rdx_reinhard_scalar(c.g, peak),
        rdx_reinhard_scalar(c.b, peak)
    );
    return rdx_finish_tonemap(by_chan, by_luma, y_tm, peak, blowout, hue_corr);
}

float3 rdx_apply_user_grading(float3 c, float peak)
{
    c = rdx_sanitize(c);
    // 1. Exposure
    c *= max(rdx_exposure, 0.0f);

    float y = rdx_luma(c);
    if (y > 1e-6f)
    {
        float y_new = y;
        // 2. Contrast around 0.18 mid-gray
        if (abs(rdx_contrast - 1.0f) > 0.001f)
        {
            y_new = pow(max(y_new / 0.18f, 1e-6f), max(rdx_contrast, 0.05f)) * 0.18f;
        }
        // 3. Highlights (strictly monotonic above 0.18 — fixes H2 solarization)
        if (abs(rdx_highlights - 1.0f) > 0.001f && y_new > 0.18f)
        {
            y_new = pow(y_new / 0.18f, max(rdx_highlights, 0.05f)) * 0.18f;
        }
        // 4. Shadows (log-symmetric power below 0.18 — fixes L1)
        if (abs(rdx_shadows - 1.0f) > 0.001f && y_new < 0.18f)
        {
            float s = saturate(y_new / 0.18f);
            float exp_s = exp2(1.0f - clamp(rdx_shadows, 0.0f, 2.0f));
            y_new = pow(s, exp_s) * 0.18f;
        }
        // 5. Flare / Black-floor fix (gentle smooth toe to true 0.0 — L1)
        if (rdx_flare > 0.001f)
        {
            float k = rdx_flare * 0.005f;
            y_new = y_new * (y_new / (y_new + k));
        }
        c *= (y_new / y);
    }

    // 6. Saturation & Highlight Saturation (luma- & hue-safe — fixes M4)
    float y2 = rdx_luma(c);
    if (abs(rdx_saturation - 1.0f) > 0.001f)
    {
        c = rdx_apply_saturation(c, y2, rdx_saturation);
    }
    if (abs(rdx_highlight_saturation - 1.0f) > 0.001f && y2 > 0.18f)
    {
        float hw = smoothstep(0.18f, max(peak, 1.0f), y2);
        float hs = lerp(1.0f, rdx_highlight_saturation, hw);
        c = rdx_apply_saturation(c, y2, hs);
    }
    return rdx_sanitize(c);
}



float3 velo_hdr_join(float3 lut_result, float3 ungraded, float3 grade_log, float lut_scale, float lut_offset,
                     Texture3D<float4> lut, SamplerState lut_sampler, bool is_hdr, float2 position)
{
    float3 rdx_out = lut_result;
        if (rdx_flags > 0.5f && is_hdr)
        {
            int rdx_tm = (int)round(rdx_tone_map_type);
            bool rdx_vanilla_dirty =
                (abs(rdx_exposure - 1.0f) > 0.001f) ||
                (abs(rdx_highlights - 1.0f) > 0.001f) ||
                (abs(rdx_shadows - 1.0f) > 0.001f) ||
                (abs(rdx_contrast - 1.0f) > 0.001f) ||
                (abs(rdx_saturation - 1.0f) > 0.001f) ||
                (abs(rdx_highlight_saturation - 1.0f) > 0.001f) ||
                (rdx_blowout > 0.001f) ||
                (rdx_flare > 0.001f) ||
                (abs(rdx_game_nits - 203.0f) > 0.5f);

            if (rdx_tm != 0 || rdx_vanilla_dirty)
            {
                // Composite HDR output is always direct linear AP1 nits (1.0 = 1.0 cd/m^2,
                // verified by 6c948c6e PQ encode multiplying by 1e-4). Using exact 1.0 avoids any
                // discontinuous scale jump if LUT2 darkens during fades or overlays.
                const float rdx_units_per_nit = 1.0f;

                // Clamp effective paper white <= target peak so GameNits > PeakNits cannot exceed PeakNits (M1)
                float rdx_eff_peak = max(rdx_peak_nits, 100.0f);
                float rdx_eff_game = clamp(rdx_game_nits, 50.0f, rdx_eff_peak);
                float rdx_pw_units = rdx_eff_game * rdx_units_per_nit;
                float rdx_peak_ratio = max(rdx_eff_peak / rdx_eff_game, 1.0f);
                float rdx_base_pw = 203.0f * rdx_units_per_nit;
                float3 rdx_vanilla = rdx_sanitize(rdx_out) / max(rdx_base_pw, 1e-4f);

                if (rdx_tm == 0)
                {
                    // Vanilla mode with user grading overrides
                    float3 rdx_norm = rdx_apply_user_grading(rdx_vanilla, rdx_peak_ratio);
                    if (rdx_blowout > 0.001f)
                    {
                        float y_v = max(rdx_luma(rdx_norm), 0.0f);
                        float tv = saturate((y_v - 0.18f) / max(rdx_peak_ratio - 0.18f, 0.1f));
                        rdx_norm = lerp(rdx_norm, float3(y_v, y_v, y_v), saturate(rdx_blowout * tv * tv));
                    }
                    rdx_out = clamp(rdx_norm, 0.0f, rdx_peak_ratio) * rdx_pw_units;
                }
                else
                {
                    // LUT2-anchored RenoDX HDR Upgrade:
                    // Preserve 100% of the game's LUT1+LUT2 chromaticity, dynamic LUT transitions,
                    // menu grading, and ACES highlight desaturation (rdx_vanilla), while smoothly
                    // un-compressing LUT2's highlight shoulder above y_van > 0.5 using pre-LUT2 linear
                    // scene energy so RenoDRT/ACES/DICE/Reinhard can scale peaks cleanly up to true
                    // rdx_peak_nits (200-4000 nits) with clean dynamic transitions.
                    float3 rdx_ungraded = rdx_sanitize(float3(ungraded.x, ungraded.y, ungraded.z));
                    float3 rdx_pre_lut2 = rdx_sanitize(float3(0.18f * exp2(grade_log.x), 0.18f * exp2(grade_log.y), 0.18f * exp2(grade_log.z)) - 0.00310505204834044f);

                    float rdx_y_ug = rdx_luma(rdx_ungraded);
                    float rdx_y_gr = rdx_luma(rdx_pre_lut2);
                    float rdx_y_van = rdx_luma(rdx_vanilla);

                    // Beyond LUT1's 14-stop ceiling (~16..48), smoothly restore ungraded specular peak energy
                    float rdx_y_lin = rdx_y_gr;
                    if (rdx_y_ug > 16.0f && rdx_y_ug > rdx_y_gr)
                    {
                        rdx_y_lin = lerp(rdx_y_gr, rdx_y_ug, smoothstep(16.0f, 48.0f, rdx_y_ug));
                    }

                    // Probe LUT2's actual neutral diffuse-white scale (at scene 1.0) and ceiling peak
                    // on the current frame (2 constant texel fetches = L1 cache hit across all pixels).
                    float rdx_uv_w1 = mad(lut_scale, 0.59508669376373291015625f, lut_offset);
                    float rdx_lut_w1 = rdx_luma(rdx_sanitize(lut.SampleLevel(lut_sampler, float3(rdx_uv_w1, rdx_uv_w1, rdx_uv_w1), 0.0f).xyz)) / max(rdx_base_pw, 1e-4f);
                    float rdx_lut_peak = rdx_luma(rdx_sanitize(lut.SampleLevel(lut_sampler, float3(1.0f, 1.0f, 1.0f), 0.0f).xyz)) / max(rdx_base_pw, 1e-4f);

                    // Exposure-match pre-LUT2 linear luminance to LUT2's exact 1.0 diffuse-white output
                    // so we never apply a +1 EV blow-out on mid-bright surfaces or transition flashes.
                    float rdx_y_lin_matched = rdx_y_lin * clamp(rdx_lut_w1, 0.1f, 1.5f);

                    // Un-compress ONLY LUT2's upper highlight ceiling (> 65% of LUT2's own peak,
                    // e.g. > ~500 nits on an 800-nit display) so normal sunlit surfaces, dynamic LUT2
                    // transitions, and menu grading stay 100% intact while true speculars scale to peak.
                    float rdx_sh_lo = max(rdx_lut_peak * 0.65f, 1.5f);
                    float rdx_sh_hi = max(rdx_lut_peak * 0.95f, rdx_sh_lo + 0.15f);
                    float rdx_max_uncomp = clamp(max(rdx_peak_ratio / max(rdx_lut_peak, 1.0f) * 1.5f, 4.0f), 4.0f, 16.0f);
                    float3 rdx_graded_hdr = rdx_vanilla;
                    if (rdx_lut_peak > 1.5f && rdx_y_van > rdx_sh_lo && rdx_y_lin_matched > rdx_y_van)
                    {
                        float rdx_uncomp_w = smoothstep(rdx_sh_lo, rdx_sh_hi, rdx_y_van);
                        float rdx_y_restored = lerp(rdx_y_van, rdx_y_lin_matched, rdx_uncomp_w);
                        rdx_graded_hdr = rdx_vanilla * min(rdx_y_restored / rdx_y_van, rdx_max_uncomp);
                    }

                    float3 rdx_scene = lerp(rdx_ungraded, rdx_graded_hdr, saturate(rdx_color_grade_strength));

                    // Apply RenoDX grading before tone mapping (tone mapper 5: RenoDX's own, inside it)
                    if (rdx_tm != 5 && rdx_tm != 6)
                        rdx_scene = rdx_apply_user_grading(rdx_scene, rdx_peak_ratio);

                    float3 rdx_mapped;
                    if (rdx_tm == 1)
                        rdx_mapped = rdx_tonemap_renodrt(rdx_scene, rdx_peak_ratio, rdx_blowout, rdx_hue_correction);
                    else if (rdx_tm == 2)
                        rdx_mapped = rdx_tonemap_aces(rdx_scene, rdx_peak_ratio, rdx_blowout, rdx_hue_correction);
                    else if (rdx_tm == 3)
                        rdx_mapped = rdx_tonemap_dice(rdx_scene, rdx_peak_ratio, rdx_blowout, rdx_hue_correction);
                    else if (rdx_tm == 5 || rdx_tm == 6)
                    {
                        // RenoDX's own path, as its draw::ToneMapPass(untonemapped, graded) runs it (BT.709, 1.0 =
                        // diffuse white): the scene before LUT2 as the untonemapped colour (LUT1's grade, with the
                        // ungraded energy above LUT1's ceiling, exposure-matched to LUT2's diffuse white), the
                        // game's finished picture as the graded one. The game's picture is already HDR (LUT2 reaches
                        // rdx_lut_peak), so the neutral curve the grade is measured against is RenoDRT's neutral
                        // curve to that same peak, not RenoDX's SDR one: UpgradeToneMap then keeps the game's grade
                        // and gives back only the energy the game's curve took above it.
                        float3 rdx_graded_709 = renodx::color::bt709::from::AP1(rdx_vanilla);
                        float3 rdx_untm_709;
                        if (rdx_renodx_upgrade > 0.5f)
                        {
                            float3 rdx_untm_ap1 = rdx_pre_lut2 * (rdx_y_lin_matched / max(rdx_y_gr, 1e-6f));
                            rdx_untm_709 = renodx::color::bt709::from::AP1(rdx_untm_ap1);
                            renodx::tonemap::renodrt::Config rdx_nc = renodx::tonemap::renodrt::config::Create();
                            rdx_nc.nits_peak = max(rdx_lut_peak, 1.0f) * 100.0f;
                            rdx_nc.mid_gray_value = 0.18f;
                            rdx_nc.mid_gray_nits = 18.0f;
                            rdx_nc.exposure = 1.0f;
                            rdx_nc.highlights = 1.0f;
                            rdx_nc.shadows = 1.0f;
                            rdx_nc.contrast = 1.0f;
                            rdx_nc.saturation = 1.0f;
                            rdx_nc.dechroma = 0.0f;
                            rdx_nc.flare = 0.0f;
                            rdx_nc.per_channel = false;
                            rdx_nc.hue_correction_strength = 0.0f;
                            rdx_nc.working_color_space = 0.0f;
                            float3 rdx_neutral_709 = renodx::tonemap::renodrt::BT709(rdx_untm_709, rdx_nc);
                            float3 rdx_graded_c = rdx_graded_709;
                            if (rdx_blowout_restoration > 0.0f || rdx_grade_hue_correction > 0.0f || rdx_saturation_correction > 0.0f)
                                rdx_graded_c = renodx::draw::ApplyPerChannelCorrection(rdx_untm_709, rdx_graded_709,
                                    rdx_blowout_restoration, rdx_grade_hue_correction, rdx_saturation_correction);
                            rdx_untm_709 = renodx::tonemap::UpgradeToneMap(rdx_untm_709, rdx_neutral_709, rdx_graded_c,
                                saturate(rdx_color_grade_strength));
                        }
                        else
                        {
                            // composite LUT2 decompression (the A/B): its scene as it was.
                            rdx_untm_709 = renodx::color::bt709::from::AP1(rdx_scene);
                        }
                        rdx_untm_709 = max(rdx_untm_709, 0.0f);

                        float3 rdx_709;
                        if (rdx_tm == 6)
                        {
                            // RenoDX's PsychoV-22, to the peak over diffuse white,
                            // anchored at mid grey, then its gamma correction.
                            float rdx_pv_peak = rdx_eff_peak / rdx_eff_game;
                            if (rdx_gamma_correction > 0.5f)
                                rdx_pv_peak = renodx::color::correct::GammaSafe(rdx_pv_peak, true, rdx_gamma_correction > 1.5f ? 2.4f : 2.2f);
                            rdx_709 = renodx::tonemap::psychov::psychotm_test22(
                                rdx_untm_709, rdx_pv_peak,
                                rdx_exposure, rdx_highlights, rdx_shadows, rdx_contrast, rdx_saturation,
                                1.0f, max(rdx_white_clip, 1.0f), 1.0f, 1.0f, 0,
                                1.0f, 0.18f, 0.18f, 1.0f, 1, 1.0f, 0.0f);
                        }
                        else
                        {
                            // RenoDX's RenoDRT with its grading, as draw::ToneMapPass sets it up.
                            renodx::tonemap::Config rdx_tmc = renodx::tonemap::config::Create();
                            rdx_tmc.type = renodx::tonemap::config::type::RENODRT;
                            rdx_tmc.peak_nits = rdx_eff_peak;
                            rdx_tmc.game_nits = rdx_eff_game;
                            rdx_tmc.gamma_correction = round(rdx_gamma_correction);
                            rdx_tmc.exposure = rdx_exposure;
                            rdx_tmc.highlights = rdx_highlights;
                            rdx_tmc.shadows = rdx_shadows;
                            rdx_tmc.contrast = rdx_contrast;
                            rdx_tmc.saturation = rdx_saturation;
                            rdx_tmc.reno_drt_blowout = -1.0f * (rdx_highlight_saturation - 1.0f);
                            rdx_tmc.reno_drt_dechroma = rdx_blowout;
                            rdx_tmc.reno_drt_flare = 0.10f * pow(saturate(rdx_flare), 10.0f);
                            rdx_tmc.reno_drt_per_channel = rdx_per_channel > 0.5f;
                            rdx_tmc.reno_drt_hue_correction_method = round(rdx_hue_processor);
                            rdx_tmc.reno_drt_white_clip = max(rdx_white_clip, 1.0f);
                            rdx_tmc.hue_correction_strength = rdx_hue_correction;
                            rdx_709 = renodx::tonemap::config::Apply(rdx_untm_709, rdx_tmc);
                        }
                        if (rdx_gamma_correction > 0.5f)
                            rdx_709 = renodx::color::correct::GammaSafe(rdx_709, false, rdx_gamma_correction > 1.5f ? 2.4f : 2.2f);
                        rdx_mapped = clamp(renodx::color::ap1::from::BT709(rdx_709), 0.0f, rdx_peak_ratio);
                    }
                    else
                        rdx_mapped = rdx_tonemap_reinhard(rdx_scene, rdx_peak_ratio, rdx_blowout, rdx_hue_correction);

                    rdx_out = rdx_mapped * rdx_pw_units;

                    // An HDR screenshot (velo-gpu hdrshot.rs, tone mapper 10 or 11): the scene before the
                    // tone mapping instead, ungraded (10) or through the game's grade (11), 100 nits a unit,
                    // and a marker in the top left corner (red or blue) for the frame read back.
                    if (rdx_tm >= 10)
                    {
                        rdx_out = ((rdx_tm == 10) ? rdx_ungraded : rdx_graded_hdr) * 100.0f;
                        if (position.x < 4.0f && position.y < 4.0f)
                            rdx_out = (rdx_tm == 10) ? float3(1000.0f, 0.0f, 0.0f) : float3(0.0f, 0.0f, 1000.0f);
                    }
                }
            }
        }
    return rdx_out;
}
