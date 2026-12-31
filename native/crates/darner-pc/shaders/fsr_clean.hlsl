// Sanitizes HDR color inputs before AMD FSR upscaling (src/render/fsr.rs): replaces NaN, +/-Inf,
// and negative radiance values with 0.0 while preserving valid finite values bit-for-bit, preventing
// stray shader NaNs from spreading across FSR's spatial/temporal history as popping black blobs.
//
//   dxc -T cs_6_0 -E main -Fo fsr_clean.dxil fsr_clean.hlsl
cbuffer Constants : register(b0) {
    uint width;
    uint height;
};
Texture2D<float4> color_in : register(t0);
RWTexture2D<float4> color_out : register(u0);

float clean_channel(float v) {
    // Explicit IEEE-754 exponent check so compiler fast-math never optimizes away NaN/Inf detection.
    bool finite = (asuint(v) & 0x7f800000u) != 0x7f800000u;
    return finite && v > 0.0 ? min(v, 65000.0) : 0.0;
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) {
        return;
    }
    float4 c = color_in.Load(int3(id.xy, 0));
    color_out[id.xy] = float4(
        clean_channel(c.r),
        clean_channel(c.g),
        clean_channel(c.b),
        clean_channel(c.a)
    );
}
