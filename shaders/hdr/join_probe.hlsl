// Compiles velo_hdr_join alone (dxc -T ps_6_0 -E main), to read its DXIL: not a shader any pipeline uses.
#include "join.hlsl"
Texture3D<float4> t_lut : register(t0);
SamplerState s_lut : register(s0);
float4 main(float4 pos : SV_Position, float3 a : A, float3 b : B, float3 c : C, float2 d : D, uint e : E) : SV_Target0
{
    return float4(velo_hdr_join(a, b, c, d.x, d.y, t_lut, s_lut, e != 0u, pos.xy), 1.0f);
}
